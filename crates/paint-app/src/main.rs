//! Окно редактора: холст, панели по образцу, рисование на выбранном слое, открытие `.sai2`.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod assets;
mod menu_icons;
mod library;
mod i18n;
mod file_viewer;
mod icons;
mod pen;
mod ruler;
mod sai_ui;
mod dialog_form;
mod sai2_icons;
mod sai2_metrics;
mod keys;
mod settings;
mod update;
mod files;
mod presets;
mod virtual_pen;
mod dlog;
mod clip;
mod self_test;
mod plugins;
mod recording;
mod scene3d;
mod actions;
mod gpu_3d;
mod gpu_composite;
mod gpu_live;
mod gpu_device;
mod gpu_filter;
mod gpu_wet;
mod gpu_tip;
mod gpu_liquify;
mod gpu_willow;
mod mouse_track;
mod willow;
mod puppet_ui;
mod timeline;
mod dock;
mod customize;
#[cfg(target_os = "macos")]
mod mac_menu;
mod mac_gesture;
mod lassofill;
mod enclosefill;
mod gpu_fill;
mod liquify;
mod layer_style;
mod canvas_settings;
mod canvas_presets;
mod layer_row_ui;
mod new_canvas;
mod home_calendar;

use i18n::{tr, trf};
use eframe::egui::{self, Color32, Pos2, Rect, Vec2};
use paint_core::tile::{Key, TILE};
use paint_core::mix::MixParams;
use paint_core::selection::Combine;
use paint_brush::{TexChoice, ToolKind};
use settings::SettingsFile;
use paint_core::{
    BlendMode, BrushParams, Document, InputPoint, Layer, LiveStroke, Stabilizer, Stroke,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Диапазоны полоски размера кисти, как в SAI 2: имя, наименьший и наибольший размер.
const SIZE_RANGES: [(&str, f32, f32); 5] = [("×0.1", 0.1, 10.0), ("×1", 1.0, 100.0), ("×5", 5.0, 500.0), ("×10", 10.0, 1000.0), ("×50", 50.0, 5000.0)];

/// Плитка показа: 256×256 точек, то есть 4×4 плитки ядра. Одна текстура на плитку.
const DT: i32 = 256;

/// Наибольшая сторона холста в окне программы.
const MAX_SIDE: u32 = 30_000;

/// Тень холста: мягкий край и сдвиг вниз, вдвое меньше эталона C3 (8 pt / 5 pt).
const CANVAS_SHADOW_EXTENT: f32 = 4.0;
const CANVAS_SHADOW_DROP: f32 = 2.5;
/// Плотность тени та же, что у эталона: 0.14.
const CANVAS_SHADOW_ALPHA: u8 = 36;

/// Инерция панорамы: окно оценки скорости, постоянная трения и пределы.
const PAN_WINDOW: f64 = 0.08;
const PAN_TAU: f32 = 0.16;
const PAN_MIN_START: f32 = 60.0;
const PAN_MIN_SPEED: f32 = 15.0;
const PAN_MAX_SPEED: f32 = 6000.0;
const PAN_MAX_DISTANCE: f32 = 400.0;
const PAN_MAX_DT: f32 = 0.1;

/// Режимы в том же порядке, что в списке образца.
const MODES: [(BlendMode, &str); 28] = [
    (BlendMode::Normal, "Обычный"),
    (BlendMode::Multiply, "Умножение"),
    (BlendMode::Screen, "Экран"),
    (BlendMode::Overlay, "Перекрытие"),
    (BlendMode::Shade, "Тень"),
    (BlendMode::Shine, "Сияние"),
    (BlendMode::ShadeShine, "Тень/Сияние"),
    (BlendMode::Burn, "Затемнение"),
    (BlendMode::Dodge, "Осветление"),
    (BlendMode::BurnDodge, "Затемнение/Осветление"),
    (BlendMode::Darken, "Темнее"),
    (BlendMode::ColorBurn, "Затемнение основы"),
    (BlendMode::LinearBurn, "Линейный затемнитель"),
    (BlendMode::DarkerColor, "Темнее цвет"),
    (BlendMode::Lighten, "Светлее"),
    (BlendMode::ColorDodge, "Осветление основы"),
    (BlendMode::LinearDodge, "Линейный осветлитель"),
    (BlendMode::LighterColor, "Светлее цвет"),
    (BlendMode::SoftLight, "Мягкий свет"),
    (BlendMode::HardLight, "Жёсткий свет"),
    (BlendMode::VividLight, "Яркий свет"),
    (BlendMode::LinearLight, "Линейный свет"),
    (BlendMode::PinLight, "Точечный свет"),
    (BlendMode::HardMix, "Жёсткое смешение"),
    (BlendMode::Difference, "Разница"),
    (BlendMode::Exclusion, "Исключение"),
    (BlendMode::Subtract, "Вычитание"),
    (BlendMode::Divide, "Деление"),
];

/// Сетка размеров кисти — таблица SAI 2017 целиком (0,6…5000).
const SIZES: [f32; 50] = [
    0.6, 0.8, 1.0, 1.3, 1.6, 2.0, 2.5, 3.0, 3.5, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 12.0, 14.0,
    16.0, 20.0, 25.0, 30.0, 35.0, 40.0, 50.0, 60.0, 70.0, 80.0, 100.0, 120.0, 160.0, 200.0, 250.0,
    300.0, 350.0, 400.0, 450.0, 500.0, 600.0, 700.0, 800.0, 1000.0, 1200.0, 1600.0, 2000.0, 2500.0,
    3000.0, 3500.0, 4000.0, 5000.0,
];

/// Настройки «Окно → Показать»: ключи и названия (по порядку `WindowOpts::show`).
const SHOW_KEYS: [&str; 7] = ["show_navigator", "show_layers", "show_color", "show_tools", "show_quickbar", "show_tabs", "show_status"];
const SHOW_NAMES: [&str; 7] = ["Навигатор", "Слои", "Цвет", "Инструменты", "Быстрая панель", "Вкладки видов", "Строка состояния"];

/// Пункты «Файл → Экспорт»: сведённые картинки, затем форматы со слоями.
const EXPORTS: [(&str, &str); 10] = [
    ("PNG (сведённая картинка)", "png"),
    ("JPEG (качество 92)", "jpg"),
    ("BMP", "bmp"),
    ("TGA", "tga"),
    ("TIFF (сведённая картинка)", "tiff"),
    ("WebP (без потерь)", "webp"),
    ("QOI", "qoi"),
    ("PSD (со слоями)", "psd"),
    ("PSB (большой PSD, со слоями)", "psb"),
    ("OpenRaster (.ora, со слоями)", "ora"),
];

/// Следующее свободное имя с номером: `рисунок.sai2` → `рисунок_001.sai2`, `рисунок_009.sai2` →
/// `рисунок_010.sai2` (ширина номера сохраняется, не меньше трёх цифр); занятые номера пропускаются.
fn numbered_path(path: &std::path::Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    let (base, mut n, width) = match stem.rsplit_once('_') {
        Some((b, d)) if !d.is_empty() && d.len() <= 9 && d.bytes().all(|c| c.is_ascii_digit()) => (b.to_string(), d.parse::<u64>().unwrap_or(0), d.len().max(3)),
        _ => (stem.clone(), 0, 3),
    };
    loop {
        n += 1;
        let name = match &ext {
            Some(e) => format!("{base}_{n:0width$}.{e}"),
            None => format!("{base}_{n:0width$}"),
        };
        let candidate = path.with_file_name(name);
        if !candidate.exists() {
            return candidate;
        }
    }
}

/// Пиксельная сетка: линии между пикселями холста в видимой части окна (при большом увеличении).
fn draw_pixel_grid(painter: &egui::Painter, xf: ViewXf, rect: Rect, w: f32, h: f32) {
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()].map(|p| xf.to_canvas(p));
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for c in corners {
        (x0, y0, x1, y1) = (x0.min(c.x), y0.min(c.y), x1.max(c.x), y1.max(c.y));
    }
    let (x0, y0) = (x0.floor().max(0.0), y0.floor().max(0.0));
    let (x1, y1) = (x1.ceil().min(w), y1.ceil().min(h));
    if x1 <= x0 || y1 <= y0 || (x1 - x0) * (y1 - y0) > 400_000.0 {
        return;
    }
    let stroke = egui::Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(128, 128, 128, 90));
    let mut x = x0;
    while x <= x1 {
        painter.line_segment([xf.to_screen(Vec2::new(x, y0)), xf.to_screen(Vec2::new(x, y1))], stroke);
        x += 1.0;
    }
    let mut y = y0;
    while y <= y1 {
        painter.line_segment([xf.to_screen(Vec2::new(x0, y)), xf.to_screen(Vec2::new(x1, y))], stroke);
        y += 1.0;
    }
}

/// Расширение формата, в который программа сохраняет слои
/// (`sai2`, `ora`, `psd`, `psb`, `sssp`, `tif` — слои Photoshop в тегах TIFF).
fn layered_ext(path: &std::path::Path) -> Option<&'static str> {
    let e = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match e.as_str() {
        "sai2" => Some("sai2"),
        "ora" => Some("ora"),
        "psd" => Some("psd"),
        "psb" => Some("psb"),
        "sssp" => Some("sssp"),
        "tif" | "tiff" => Some("tif"),
        _ => None,
    }
}

/// Есть ли слой коррекции C3, который целиком хранит только `.sssp`: CMYK, «线条强化», «网点».
/// В PSD и TIFF такие слои записываются пустыми — их числа там не выразить.
fn has_sssp_only(layers: &[paint_core::Layer]) -> bool {
    layers.iter().any(|layer| {
        layer.adjust.as_ref().is_some_and(|a| a.sssp_only()) || layer.children.as_deref().is_some_and(has_sssp_only)
    })
}

/// Включён ли у слоя (или у вложенных) водяной край «watr»: только `.sai2`
/// хранит его числа, PSD и TIFF — нет. Важен сам включённый режим, а не текущая сила:
/// при силе 0 он всё равно должен остаться в проекте, а не пропасть при сохранении.
fn has_watercolor_edge(layers: &[paint_core::Layer]) -> bool {
    layers.iter().any(|layer| match &layer.effect {
        Some(paint_core::effects::Effect::Fringe { kind, .. }) => kind == b"watr",
        _ => layer.children.as_deref().is_some_and(has_watercolor_edge),
    })
}

/// Один простой растровый слой без эффектов, стилей, коррекции, маски, бумаги и вложений.
fn plain_single_layer(doc: &paint_core::Document) -> bool {
    let [layer] = doc.layers.as_slice() else { return false };
    layer.children.is_none()
        && layer.adjust.is_none()
        && layer.effect.is_none()
        && layer.styles.is_none()
        && layer.vector.is_none()
        && layer.scene3d.is_none()
        && layer.anim.is_none()
        && layer.puppet.is_none()
        && layer.mask.is_none()
        && layer.paper.is_none()
}

/// Формат сохранения по умолчанию: водяной край требует `.sai2`, три вида коррекции C3 —
/// `.sssp`, иначе PSD (хранит слои и совместим с другими программами), а законченная картинка
/// одним слоем — TIFF без потерь.
fn untitled_name(ext: &str) -> String {
    format!("{}.{ext}", trf("Новый холст {0}", &[&1]))
}

fn default_doc_ext(doc: &paint_core::Document) -> &'static str {
    if has_watercolor_edge(&doc.layers) {
        "sai2"
    } else if has_sssp_only(&doc.layers) {
        "sssp"
    } else if plain_single_layer(doc) && has_pixels(&doc.layers[0].pixels) {
        "tif"
    } else {
        "psd"
    }
}

fn has_pixels(pixels: &paint_core::tile::ColorMap) -> bool {
    pixels.tiles.values().any(|tile| tile.0.iter().any(|p| p[3] != 0))
}

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    /// Кисть из сетки инструментов слоя (`PaintApp::brush`).
    Brush,
    Hand,
    Picker,
    Zoom,
    /// Выделение прямоугольником (M).
    Marquee,
    /// Лассо (L).
    Lasso,
    /// Волшебная палочка (W).
    Wand,
    /// Заливка: связная область похожего цвета (допуск — общий с палочкой).
    Fill,
    /// Перемещение слоя или выделенного (то же — Ctrl + перетаскивание).
    Move,
    /// Поворот вида перетаскиванием вокруг середины окна (как инструмент SAI).
    RotateView,
    /// Текст: щелчок — новая надпись, по текстовому слою — правка (docs/30-text-layers.md).
    Text,
}

/// Надпись, которая сейчас правится в окне «Текст».
struct TextEditing {
    /// Слой надписи (новый слой вставлен сразу, без записи в историю).
    path: Vec<usize>,
    x: f64,
    y: f64,
    text: String,
    /// Курсор — номер знака.
    caret: usize,
    /// Слой создан этой правкой (при отмене исчезает).
    created: bool,
    /// Кривые и пиксели слоя до правки — вернуть перед записью шага.
    orig: Option<(Option<paint_core::layer::VectorData>, paint_core::tile::ColorMap)>,
    /// Остальное из файла (флаги, матрица) — сохраняется как было.
    base: Option<paint_formats::sai2_text::TextLayer>,
    /// Текст или настройки менялись.
    changed: bool,
}

/// Удержанный Esc — навигация вида, как в PhotoCraft/C3: вертикальная протяжка меняет
/// масштаб вокруг точки нажатия, горизонтальная — поворот по углу указателя вокруг
/// центра области просмотра (не вокруг центра документа).
#[derive(Clone, Copy)]
struct EscNav {
    /// Экранная точка нажатия: вокруг неё идёт масштаб.
    anchor: Pos2,
    /// Точка холста под `anchor` на момент нажатия — её и держим под пером.
    doc: Vec2,
    /// Где закончилась прошлая применённая протяжка; мелкая дрожь копится здесь.
    last: Pos2,
    /// `Some(true)` — вертикаль (масштаб), `Some(false)` — горизонталь (поворот).
    axis: Option<bool>,
}

/// Состояние Esc между кадрами: короткий тап и навигация с мышью.
#[derive(Clone, Copy, Default)]
struct EscState {
    /// Когда нажали Esc — для отличия короткого тапа от долгого удержания.
    down_at: Option<f64>,
    /// В этой сессии уже была навигация мышью: короткий тап не сбрасывает угол.
    used: bool,
    /// Кнопка/перо были нажаты до Esc: это удержание не начинает Esc-навигацию.
    blocked: bool,
    /// Текущая протяжка мышью; `None` — Esc нажат, но мышь ещё не нажата.
    nav: Option<EscNav>,
}

/// C3 `rotate_view::TAP_SECONDS`: короткий Esc — до 0.5 с.
const ESC_TAP_SECONDS: f64 = 0.5;
/// Порог первого движения Esc-навигации: джиттер пера/мыши не должен внезапно зумить холст.
const ESC_NAV_START_PX: f32 = 5.0;

/// Угол в (−180, 180], чтобы поворот вида не накапливал обороты.
fn wrap_angle(a: f32) -> f32 {
    if !a.is_finite() {
        return 0.0;
    }
    let mut x = a % 360.0;
    if x > 180.0 {
        x -= 360.0;
    } else if x <= -180.0 {
        x += 360.0;
    }
    x
}

/// Инерция панорамы: последние движения указателя/тачпада, скорость отпускания и затухание.
/// Скорость берётся только из последних [`PAN_WINDOW`] секунд, поэтому остановка перед
/// отпусканием не даёт «полёта».
#[derive(Clone, Debug, Default)]
struct PanFlick {
    /// (время, длительность кадра, экранное смещение).
    samples: Vec<(f64, f32, Vec2)>,
    /// Прошлый кадр ещё тянули холст.
    dragging: bool,
    /// Скорость скольжения, экранные точки в секунду.
    velocity: Option<Vec2>,
    /// Время прошлого кадра.
    last: Option<f64>,
}

impl PanFlick {
    fn tick(&mut self, now: f64) -> f32 {
        let dt = self.last.map_or(0.0, |last| (now - last) as f32);
        self.last = Some(now);
        if dt.is_finite() {
            dt.clamp(0.0, PAN_MAX_DT)
        } else {
            0.0
        }
    }

    fn track(&mut self, now: f64, dt: f32, delta: Vec2) {
        self.velocity = None;
        self.dragging = true;
        if delta.is_finite() && dt.is_finite() {
            self.samples.push((now, dt, delta));
        }
        self.samples.retain(|sample| now - sample.0 <= PAN_WINDOW);
    }

    fn release_velocity(&self, now: f64) -> Vec2 {
        let (mut delta, mut time) = (Vec2::ZERO, 0.0_f32);
        for &(at, dt, d) in &self.samples {
            if now - at <= PAN_WINDOW {
                delta += d;
                time += dt;
            }
        }
        if time <= 1e-4 {
            return Vec2::ZERO;
        }
        let velocity = delta / time;
        if !velocity.is_finite() {
            return Vec2::ZERO;
        }
        let speed = velocity.length();
        if speed > PAN_MAX_SPEED { velocity * (PAN_MAX_SPEED / speed) } else { velocity }
    }

    fn release(&mut self, now: f64) -> bool {
        self.dragging = false;
        let mut velocity = self.release_velocity(now);
        self.samples.clear();
        let fastest = PAN_MAX_DISTANCE / PAN_TAU;
        let speed = velocity.length();
        if speed > fastest {
            velocity *= fastest / speed;
        }
        self.velocity = (velocity.length() >= PAN_MIN_START).then_some(velocity);
        self.velocity.is_some()
    }

    fn step(&mut self, dt: f32) -> Option<Vec2> {
        let velocity = self.velocity?;
        let dt = if dt.is_finite() { dt.clamp(0.0, PAN_MAX_DT) } else { 0.0 };
        let decay = (-dt / PAN_TAU).exp();
        let moved = velocity * (PAN_TAU * (1.0 - decay));
        let next = velocity * decay;
        self.velocity = (next.is_finite() && next.length() >= PAN_MIN_SPEED).then_some(next);
        moved.is_finite().then_some(moved)
    }

    fn stop(&mut self) {
        self.velocity = None;
        self.samples.clear();
        self.dragging = false;
    }

    fn gliding(&self) -> bool {
        self.velocity.is_some()
    }
}

/// Мягкая тень под холстом: край расширен на [`CANVAS_SHADOW_EXTENT`] экранных точек и
/// сдвинут вниз на [`CANVAS_SHADOW_DROP`]; у повёрнутого холста тень повторяет его форму,
/// но свет всегда сверху, поэтому сдвиг — строго вниз по экрану.
fn draw_canvas_shadow(painter: &egui::Painter, xf: ViewXf, w: f32, h: f32) {
    if w <= 0.0 || h <= 0.0 || !xf.zoom.is_finite() || xf.zoom <= 0.0 {
        return;
    }
    let pad = CANVAS_SHADOW_EXTENT / xf.zoom;
    let shift = Vec2::new(0.0, CANVAS_SHADOW_DROP);
    let screen = |x: f32, y: f32| xf.to_screen(Vec2::new(x, y));
    // Рамка строится вокруг исходного холста и только потом сдвигается вниз: так тень
    // остаётся прижатой к краю (и чуть выступает сверху), а не отрывается от него.
    let inner = [
        screen(0.0, 0.0) + shift,
        screen(w, 0.0) + shift,
        screen(w, h) + shift,
        screen(0.0, h) + shift,
    ];
    let outer = [
        screen(-pad, -pad) + shift,
        screen(w + pad, -pad) + shift,
        screen(w + pad, h + pad) + shift,
        screen(-pad, h + pad) + shift,
    ];
    let inside = Color32::from_rgba_unmultiplied(0, 0, 0, CANVAS_SHADOW_ALPHA);
    let outside = Color32::TRANSPARENT;
    // Внутренняя часть сдвинутой тени: её край у страницы, поверх неё рисуется сам холст.
    painter.add(egui::Shape::convex_polygon(inner.to_vec(), inside, egui::Stroke::NONE));
    let mut mesh = egui::Mesh::default();
    let mut vertex = |mesh: &mut egui::Mesh, pos: Pos2, color: Color32| {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv: Pos2::ZERO, color });
        (mesh.vertices.len() - 1) as u32
    };
    for i in 0..4 {
        let j = (i + 1) % 4;
        let a = vertex(&mut mesh, inner[i], inside);
        let b = vertex(&mut mesh, inner[j], inside);
        let c = vertex(&mut mesh, outer[j], outside);
        let d = vertex(&mut mesh, outer[i], outside);
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(a, c, d);
        // Угловой клин между двумя сторонами рамки.
        let e = vertex(&mut mesh, outer[(i + 3) % 4], outside);
        mesh.add_triangle(a, e, d);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Перевод координат между экраном и холстом с учётом масштаба, поворота и зеркала вида.
/// `offset` — точка холста в левом верхнем углу области просмотра без поворота; поворот и
/// зеркало — вокруг середины области.
#[derive(Clone, Copy)]
struct ViewXf {
    mid: Pos2,
    center: Vec2,
    zoom: f32,
    cos: f32,
    sin: f32,
    flip: bool,
}

impl ViewXf {
    fn new(rect: Rect, zoom: f32, offset: Vec2, angle: f32, flip: bool) -> Self {
        let half = rect.size() / 2.0;
        let (sin, cos) = angle.sin_cos();
        Self { mid: rect.min + half, center: offset + half / zoom, zoom, cos, sin, flip }
    }

    fn to_screen(self, c: Vec2) -> Pos2 {
        let mut d = (c - self.center) * self.zoom;
        if self.flip {
            d.x = -d.x;
        }
        self.mid + Vec2::new(self.cos * d.x - self.sin * d.y, self.sin * d.x + self.cos * d.y)
    }

    fn vec_to_canvas(self, d: Vec2) -> Vec2 {
        let mut v = Vec2::new(self.cos * d.x + self.sin * d.y, -self.sin * d.x + self.cos * d.y);
        if self.flip {
            v.x = -v.x;
        }
        v / self.zoom
    }

    fn to_canvas(self, p: Pos2) -> Vec2 {
        self.center + self.vec_to_canvas(p - self.mid)
    }
}

/// Инструмент слоя контура.
#[derive(Clone, Copy, PartialEq)]
enum LineTool {
    Pen,
    Eraser,
    Weight,
    Color,
    Edit,
    Pressure,
    /// Ломаная по щелчкам.
    Line,
    /// Плавная кривая по щелчкам.
    Curve,
}

/// Что делает инструмент слоя фигур.
#[derive(Clone, Copy, PartialEq)]
enum ShapeTool {
    /// Протяжка — фигура из шаблона.
    Template,
    /// Щелчки — замкнутая фигура по точкам.
    Curve,
    Color,
    Edit,
}

/// Идёт правка кривых слоя контура: рабочая копия кривых, исходные кривые и пиксели (для
/// отмены одной записью), захваченный узел.
struct LineEdit {
    path: Vec<usize>,
    shapes: Vec<paint_formats::sai2_vector::Shape>,
    orig_pixels: paint_core::tile::ColorMap,
    node: Option<(usize, usize, usize)>,
    start_y: f32,
    start_weight: f32,
    changed: bool,
    /// Точка нажатия; узел сдвинулся (иначе щелчок по узлу — выделить его или снять).
    start: [f64; 2],
    moved: bool,
    /// Захвачен выделенный узел — едут все выделенные (как в SAI): узел и его место до сдвига.
    group: Vec<((usize, usize, usize), [f64; 2])>,
    /// Кривые менялись — слой ещё не перерисован.
    stale: bool,
}

/// Выделенные узлы слоя контура (Select CPs in Selection и т. п. в SAI). Действуют, пока
/// кривые слоя те же (`raw` — отпечаток данных слоя).
struct CpSelection {
    path: Vec<usize>,
    raw: u64,
    nodes: std::collections::BTreeSet<(usize, usize, usize)>,
}

/// Отпечаток данных кривых слоя (для кэша показа и проверки выделения узлов).
fn raw_hash(raw: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    raw.hash(&mut h);
    h.finish()
}

/// Узел на холсте (с учётом сдвига пути).
fn node_pos(shapes: &[paint_formats::sai2_vector::Shape], (si, pi, ni): (usize, usize, usize)) -> Option<[f64; 2]> {
    let p = shapes.get(si)?.paths.get(pi)?;
    let c = p.points.get(ni)?;
    Some([c.point[0] + p.offset[0], c.point[1] + p.offset[1]])
}

/// Опорная картинка: своё окно поверх холста, непрозрачность, масштаб; пипетка или Alt + щелчок берёт цвет.
struct RefImage {
    id: u64,
    name: String,
    size: [usize; 2],
    rgba: Vec<u8>,
    tex: Option<egui::TextureHandle>,
    opacity: f32,
    /// Масштаб картинки в окне (вначале — чтобы большая сторона была не больше 360 px).
    scale: f32,
}

/// Какой фильтр открыт.
#[derive(Clone, Copy, PartialEq, Debug)]
enum FilterKind {
    HueSaturation,
    BrightnessContrast,
    GaussianBlur,
    /// «Резкость» и «Сильная резкость» (как в Clip Studio Paint) — без настроек.
    Sharpen,
    SharpenMore,
    /// «Нерезкая маска»: радиус, сила, порог.
    Unsharp,
    /// «Изменение толщины линий» и «Удаление пыли» (Коррекция в CSP).
    LineWidth,
    Dust,
    /// «Эффекты» и «Отрисовка» как в CSP.
    Aberration,
    Noise,
    Mosaic,
    Crystallize,
    RetroFilm,
    Perlin,
    /// «Карандашный рисунок» и «Художественный» — свои версии (у CSP способ закрыт).
    Pencil,
    Artistic,
    /// «Размытие» как в CSP.
    Average,
    Blur,
    BlurStrong,
    Motion,
    Radial,
    Spin,
    Smoothing,
    Lens,
    /// «Искажение» как в CSP.
    Distort(paint_core::filters::DistortKind),
    /// «Уровни», «Кривые» (цветокоррекция) и «Медиана» (коррекция).
    Levels,
    Curves,
    Median,
    /// «Заменить цвет» (C3 replaceColor): допуск и сдвиг HSB исходного цвета.
    ReplaceColor,
}

/// Название фильтра на языке интерфейса.
fn filter_title(k: FilterKind) -> &'static str {
    match k {
        FilterKind::HueSaturation => tr("Тон и насыщенность"),
        FilterKind::BrightnessContrast => tr("Яркость и контраст"),
        FilterKind::GaussianBlur => tr("Размытие по Гауссу"),
        FilterKind::Sharpen => tr("Резкость"),
        FilterKind::SharpenMore => tr("Сильная резкость"),
        FilterKind::Unsharp => tr("Нерезкая маска"),
        FilterKind::LineWidth => tr("Изменение толщины линий"),
        FilterKind::Dust => tr("Удаление пыли"),
        FilterKind::Levels => tr("Уровни"),
        FilterKind::Curves => tr("Кривые"),
        FilterKind::Median => tr("Медиана"),
        FilterKind::ReplaceColor => tr("Заменить цвет"),
        FilterKind::Aberration => tr("Дисперсия"),
        FilterKind::Noise => tr("Шум"),
        FilterKind::Mosaic => tr("Мозаика"),
        FilterKind::Crystallize => tr("Кристаллизация"),
        FilterKind::RetroFilm => tr("Ретро-плёнка"),
        FilterKind::Perlin => tr("Шум Перлина"),
        FilterKind::Average => tr("Среднее"),
        FilterKind::Blur => tr("Размытие"),
        FilterKind::BlurStrong => tr("Сильное размытие"),
        FilterKind::Motion => tr("Размытие в движении"),
        FilterKind::Radial => tr("Радиальное размытие"),
        FilterKind::Spin => tr("Размытие вращением"),
        FilterKind::Smoothing => tr("Сглаживание краёв"),
        FilterKind::Lens => tr("Размытие линзы"),
        FilterKind::Pencil => tr("Карандашный рисунок"),
        FilterKind::Artistic => tr("Художественный"),
        FilterKind::Distort(k) => {
            use paint_core::filters::DistortKind as D;
            tr(match k {
                D::Pinch => "Щипок",
                D::Ripple => "Рябь",
                D::Fisheye => "Рыбий глаз",
                D::Polar => "Полярные координаты",
                D::Wave => "Волна",
                D::Twirl => "Скручивание",
            })
        }
    }
}

/// Пиксели слоя после фильтра (с учётом выделения); `color` — основной цвет (для «Удаления пыли»).
fn filter_result(f: &FilterDialog, w: u32, h: u32, color: Color32) -> paint_core::tile::ColorMap {
    use paint_core::filters::{gaussian_blur, map_pixels};
    let sel = &*f.sel;
    let amount = |x: i32, y: i32| sel.amount(x, y);
    match f.kind {
        FilterKind::HueSaturation => {
            let hs = f.hs;
            map_pixels(&f.original, &amount, &|p| hs.apply(p))
        }
        FilterKind::BrightnessContrast => paint_core::filters::brightness_contrast_map(&f.original, &amount, &f.bc),
        FilterKind::GaussianBlur => gaussian_blur(&f.original, w, h, f.radius, &amount),
        FilterKind::Levels => paint_core::filters::levels_map(&f.original, &amount, &f.levels),
        FilterKind::Curves => paint_core::filters::curves_map(&f.original, &amount, &f.curve),
        FilterKind::ReplaceColor => paint_core::filters::replace_color(&f.original, &amount, &f.replace),
        FilterKind::Median => paint_core::filters::median(&f.original, w, h, f.median_r, &amount),
        FilterKind::Sharpen | FilterKind::SharpenMore => {
            let s = if f.kind == FilterKind::Sharpen { 0.5 } else { 1.0 };
            paint_core::filters::sharpen(&f.original, w, h, s, &amount)
        }
        FilterKind::Unsharp => paint_core::filters::unsharp_mask(&f.original, w, h, f.radius, f.amount, f.threshold, &amount),
        FilterKind::LineWidth => paint_core::filters::adjust_line_width(&f.original, w, h, f.width_px, f.thicken, &amount),
        FilterKind::Dust => {
            use paint_core::filters::DustMode;
            let c = color;
            let mode = match f.dust_mode {
                1 => DustMode::FromWhite,
                2 => DustMode::GapsSurrounding,
                3 => DustMode::GapsColor([c.r(), c.g(), c.b()]),
                _ => DustMode::FromTransparency,
            };
            paint_core::filters::remove_dust(&f.original, w, h, f.dust_size, mode, &amount)
        }
        FilterKind::Aberration => paint_core::filters::chromatic_aberration(&f.original, w, h, f.ca_radial, f.ca_px, f.ca_angle, &amount),
        FilterKind::Noise => paint_core::filters::noise(&f.original, w, h, f.noise_color, f.noise_amount, &amount),
        FilterKind::Mosaic => paint_core::filters::mosaic(&f.original, w, h, f.tile, &amount),
        FilterKind::Crystallize => paint_core::filters::crystallize(&f.original, w, h, f.cell, f.randomness, f.tiling, &amount),
        FilterKind::RetroFilm => paint_core::filters::retro_film(&f.original, w, h, f.retro, &amount),
        FilterKind::Perlin => paint_core::filters::perlin_noise(&f.original, w, h, f.perlin, &amount),
        FilterKind::Average => paint_core::filters::average(&f.original, w, h, &amount),
        FilterKind::Blur | FilterKind::BlurStrong => {
            paint_core::filters::box_blur(&f.original, w, h, if f.kind == FilterKind::Blur { 1 } else { 2 }, &amount)
        }
        FilterKind::Motion => paint_core::filters::motion_blur(&f.original, w, h, f.motion, &amount),
        FilterKind::Radial => {
            let c = paint_core::filters::content_center(&f.original, w, h);
            paint_core::filters::radial_blur(&f.original, w, h, c, f.radial, &amount)
        }
        FilterKind::Spin => {
            let c = paint_core::filters::content_center(&f.original, w, h);
            paint_core::filters::spin_blur(&f.original, w, h, c, f.spin_angle, f.spin_dir, &amount)
        }
        FilterKind::Smoothing => paint_core::filters::smoothing(&f.original, w, h, &amount),
        FilterKind::Lens => paint_core::filters::lens_blur(&f.original, w, h, f.lens_radius, f.lens_sides, f.lens_highlight, &amount),
        FilterKind::Pencil => paint_core::filters::pencil_drawing(&f.original, w, h, f.pencil, &amount),
        FilterKind::Artistic => paint_core::filters::artistic(&f.original, w, h, f.artistic, &amount),
        FilterKind::Distort(_) => paint_core::filters::distort(&f.original, w, h, &f.distort, &amount),
    }
}

/// Ноутбуки с двумя видеокартами (Windows): драйверы NVIDIA и AMD находят эти имена в таблице
/// экспорта программы (её задаёт `build.rs`) и рисуют на дискретной карте, а не на встроенной.
#[cfg(windows)]
#[no_mangle]
#[used]
pub static NvOptimusEnablement: u32 = 1;
#[cfg(windows)]
#[no_mangle]
#[used]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

/// Точки пера за кадр: если их меньше `want`, путь от прошлой точки `last` через `moves`
/// делится на `want` равных по длине шагов (нажим — плавно от прошлого к `pressure`).
fn resample_moves(last: (Pos2, f32), moves: &[Pos2], pressure: f32, want: usize) -> Vec<(Pos2, f32)> {
    if moves.len() >= want {
        return moves.iter().map(|&p| (p, pressure)).collect();
    }
    let mut path = vec![last.0];
    path.extend_from_slice(moves);
    let lens: Vec<f32> = path.windows(2).map(|w| w[0].distance(w[1])).collect();
    let total: f32 = lens.iter().sum();
    if total <= 0.0 {
        return moves.iter().map(|&p| (p, pressure)).collect();
    }
    let mut out = Vec::with_capacity(want);
    let (mut seg, mut before) = (0, 0.0);
    for k in 1..=want {
        let t = k as f32 / want as f32;
        let at = total * t;
        while seg + 1 < lens.len() && before + lens[seg] < at {
            before += lens[seg];
            seg += 1;
        }
        let f = if lens[seg] > 0.0 { ((at - before) / lens[seg]).clamp(0.0, 1.0) } else { 1.0 };
        out.push((path[seg] + (path[seg + 1] - path[seg]) * f, last.1 + (pressure - last.1) * t));
    }
    out
}

/// Чтение файла: сбой разбора (испорченный файл) — ошибка, а не падение программы со всеми
/// вкладками.
fn read_guarded<T>(f: impl FnOnce() -> Result<T, Box<dyn std::error::Error>>) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(_) => Err(String::from(tr("файл повреждён"))),
    }
}

/// Открытый фильтр: настройки, слой и его исходные пиксели (для предпросмотра и отмены).
/// Копия дешёвая (пиксели и выделение — общие): её считает фоновый поток предпросмотра.
#[derive(Clone)]
struct FilterDialog {
    kind: FilterKind,
    hs: paint_core::filters::HueSaturation,
    bc: paint_core::filters::BrightnessContrast,
    levels: paint_core::filters::Levels,
    curve: paint_core::curve::PressureCurve,
    /// «Заменить цвет»: исходный цвет, допуск и сдвиги HSB.
    replace: paint_core::filters::ReplaceColor,
    /// «Заменить цвет»: следующий щелчок по холсту берёт исходный цвет (пипетка).
    pick_source: bool,
    median_r: u32,
    radius: f64,
    /// Нерезкая маска: сила (1 = 100 %) и порог 0–255.
    amount: f64,
    threshold: u8,
    /// Толщина линий: на сколько px и утолщить ли; пыль: размер (точек) и что делать (0–3).
    width_px: u32,
    thicken: bool,
    dust_size: u32,
    dust_mode: u8,
    /// Эффекты: аберрация (по кругу, px, угол), шум (цветной, сила), мозаика, кристаллизация
    /// (ячейка, разброс, бесшовно), ретро-плёнка, шум Перлина.
    ca_radial: bool,
    ca_px: f64,
    ca_angle: f64,
    noise_color: bool,
    noise_amount: f64,
    tile: u32,
    cell: u32,
    randomness: f64,
    tiling: bool,
    retro: paint_core::filters::RetroFilm,
    perlin: paint_core::filters::Perlin,
    /// Размытие: в движении, радиальное, вращением (угол и направление), линза (радиус, углы, блики).
    motion: paint_core::filters::Streak,
    radial: paint_core::filters::Streak,
    spin_angle: f64,
    spin_dir: u8,
    lens_radius: f64,
    lens_sides: u32,
    lens_highlight: f64,
    /// Искажение: середина, радиус, сила, волна, полярный режим.
    distort: paint_core::filters::Distort,
    pencil: paint_core::filters::Pencil,
    artistic: paint_core::filters::Artistic,
    preview: bool,
    path: Vec<usize>,
    original: Arc<paint_core::tile::ColorMap>,
    /// Выделение на момент открытия (фильтр действует по нему).
    sel: Arc<paint_core::selection::Selection>,
    /// Настройки изменились — пересчитать предпросмотр.
    dirty: bool,
}

/// Изменились ли настройки фильтра, влияющие на предпросмотр (всё, кроме служебных полей
/// открытого окна: пути слоя, исходных пикселей, выделения и флагов интерфейса).
fn filter_changed(a: &FilterDialog, b: &FilterDialog) -> bool {
    a.kind != b.kind
        || a.hs != b.hs
        || a.bc != b.bc
        || a.levels != b.levels
        || a.curve != b.curve
        || a.replace != b.replace
        || a.median_r != b.median_r
        || a.radius != b.radius
        || a.amount != b.amount
        || a.threshold != b.threshold
        || a.width_px != b.width_px
        || a.thicken != b.thicken
        || a.dust_size != b.dust_size
        || a.dust_mode != b.dust_mode
        || a.ca_radial != b.ca_radial
        || a.ca_px != b.ca_px
        || a.ca_angle != b.ca_angle
        || a.noise_color != b.noise_color
        || a.noise_amount != b.noise_amount
        || a.tile != b.tile
        || a.cell != b.cell
        || a.randomness != b.randomness
        || a.tiling != b.tiling
        || a.retro != b.retro
        || a.perlin != b.perlin
        || a.motion != b.motion
        || a.radial != b.radial
        || a.spin_angle != b.spin_angle
        || a.spin_dir != b.spin_dir
        || a.lens_radius != b.lens_radius
        || a.lens_sides != b.lens_sides
        || a.lens_highlight != b.lens_highlight
        || a.distort != b.distort
        || a.pencil != b.pencil
        || a.artistic != b.artistic
        || a.preview != b.preview
}

/// Все настройки открытого фильтра в единой форме (как панель «Тон и насыщенность»):
/// подпись 91 px, толстая полоса 238 px, поле значения 82×33 px, флажки 32 px,
/// переключатели — кнопками. Нижний ряд [Предпросмотр] [Сбросить] … [Подтвердить]
/// добавляет вызывающий через `Form::footer`.
fn filter_form_ui(form: &mut crate::dialog_form::Form, f: &mut FilterDialog, canvas: (f64, f64)) {
    use paint_core::filters::DistortKind as D;
    match f.kind {
        FilterKind::HueSaturation => {
            form.slider_i32(tr("Тон:"), &mut f.hs.hue, -180..=180, "");
            form.slider_i32(tr("Насыщенность:"), &mut f.hs.saturation, -100..=100, "");
            form.slider_i32(tr("Яркость:"), &mut f.hs.luminance, -100..=100, "");
            form.check(tr("Окрасить"), &mut f.hs.colorize);
        }
        FilterKind::ReplaceColor => {
            if form.swatch(tr("Исходный цвет:"), f.replace.source, "") {
                f.pick_source = true;
                form.changed = true;
            }
            let hint = if f.pick_source { tr("Кликните по холсту") } else { tr("Взять цвет с холста") };
            form.note(hint);
            if f.pick_source {
                form.note(tr("Пипетка: щелчок по холсту задаёт исходный цвет"));
            }
            let mut tol = f.replace.tolerance as i32;
            if form.slider_i32(tr("Допуск:"), &mut tol, 0..=100, "") {
                f.replace.tolerance = tol.clamp(0, 100) as u8;
            }
            form.slider_i32(tr("Тон:"), &mut f.replace.hue, -180..=180, "°");
            form.slider_i32(tr("Насыщенность:"), &mut f.replace.saturation, -100..=100, "");
            form.slider_i32(tr("Яркость:"), &mut f.replace.lightness, -100..=100, "");
            let t = f.replace.target();
            form.swatch(tr("Результат:"), t, &format!("#{:02X}{:02X}{:02X}", t[0], t[1], t[2]));
        }
        FilterKind::BrightnessContrast => {
            form.slider_i32(tr("Яркость:"), &mut f.bc.brightness, -100..=100, "");
            form.slider_i32(tr("Контраст:"), &mut f.bc.contrast, -100..=100, "");
            form.slider_i32(tr("Глубина:"), &mut f.bc.depth, -100..=100, "");
        }
        FilterKind::GaussianBlur => {
            form.slider_f64(tr("Радиус:"), &mut f.radius, 0.1, 40.0, false, 1, 0.1, " px");
        }
        FilterKind::Average | FilterKind::Blur | FilterKind::BlurStrong | FilterKind::Smoothing => {
            form.note(tr("Без настроек — OK применяет."));
        }
        FilterKind::Motion | FilterKind::Radial => {
            let motion = f.kind == FilterKind::Motion;
            let st = if motion { &mut f.motion } else { &mut f.radial };
            if motion {
                form.slider_f64(tr("Сила:"), &mut st.strength, 1.0, 300.0, false, 0, 1.0, " px");
                form.slider_f64(tr("Угол:"), &mut st.angle, 0.0, 360.0, false, 0, 1.0, "°");
            } else {
                form.slider_f64(tr("Сила:"), &mut st.strength, 0.01, 1.0, false, 2, 0.01, "");
            }
            let names: [(u8, &str); 3] = if motion {
                [(0, tr("В обе стороны")), (1, tr("Вперёд")), (2, tr("Назад"))]
            } else {
                [(0, tr("В обе стороны")), (1, tr("Наружу")), (2, tr("Внутрь"))]
            };
            form.radio(tr("Направление:"), &mut st.dir, &names);
            form.check(tr("Плавно"), &mut st.smooth);
        }
        FilterKind::Spin => {
            form.slider_f64(tr("Угол:"), &mut f.spin_angle, 1.0, 180.0, false, 0, 1.0, "°");
            let names: [(u8, &str); 3] = [(0, tr("В обе стороны")), (1, tr("По часовой")), (2, tr("Против часовой"))];
            form.radio(tr("Направление:"), &mut f.spin_dir, &names);
        }
        FilterKind::Pencil => {
            let p = &mut f.pencil;
            form.slider_f64(tr("Толщина линий:"), &mut p.thickness, 1.0, 20.0, false, 1, 0.1, " px");
            form.slider_f64(tr("Темнота:"), &mut p.darkness, 0.0, 1.0, false, 2, 0.0, "");
            form.slider_f64(tr("Штриховка:"), &mut p.hatching, 0.0, 1.0, false, 2, 0.0, "");
            form.check(tr("Оставить цвет"), &mut p.color);
        }
        FilterKind::Artistic => {
            let a = &mut f.artistic;
            let mut radius = a.radius as i32;
            if form.slider_i32(tr("Мазок:"), &mut radius, 1..=12, " px") {
                a.radius = radius.clamp(1, 12) as u32;
            }
            let mut levels = a.levels as i32;
            if form.slider_i32(tr("Уровни яркости:"), &mut levels, 1..=16, "") {
                a.levels = levels.clamp(1, 16) as u32;
            }
            form.slider_f64(tr("Контуры:"), &mut a.edges, 0.0, 1.0, false, 2, 0.0, "");
        }
        FilterKind::Distort(k) => {
            let (w, h) = canvas;
            let d = &mut f.distort;
            if k != D::Wave {
                form.slider_f64(tr("Середина X:"), &mut d.center.0, 0.0, w, false, 0, 1.0, " px");
                form.slider_f64(tr("Середина Y:"), &mut d.center.1, 0.0, h, false, 0, 1.0, " px");
            }
            if !matches!(k, D::Wave | D::Polar) {
                form.slider_f64(tr("Радиус:"), &mut d.radius, 1.0, w.max(h), false, 0, 1.0, " px");
            }
            match k {
                D::Pinch | D::Fisheye => {
                    let (lo, hi) = if k == D::Pinch { (-1.0, 1.0) } else { (0.0, 0.95) };
                    form.slider_f64(tr("Сила:"), &mut d.amount, lo, hi, false, 2, 0.0, "");
                }
                D::Twirl => {
                    form.slider_f64(tr("Угол:"), &mut d.amount, -720.0, 720.0, false, 0, 1.0, "°");
                }
                D::Ripple | D::Wave => {
                    form.slider_f64(tr("Размах:"), &mut d.amplitude, 0.0, 100.0, false, 1, 0.0, " px");
                    form.slider_f64(tr("Длина волны:"), &mut d.wavelength, 2.0, 400.0, false, 1, 0.0, " px");
                    if k == D::Wave {
                        form.slider_f64(tr("Угол:"), &mut d.angle, 0.0, 360.0, false, 0, 1.0, "°");
                        let shapes: [(u8, &str); 3] = [(0, tr("Синус")), (1, tr("Треугольник")), (2, tr("Прямоугольник"))];
                        form.radio(tr("Форма:"), &mut d.shape, &shapes);
                    }
                }
                D::Polar => {
                    let modes: [(bool, &str); 2] = [(true, tr("Прямоугольные → полярные")), (false, tr("Полярные → прямоугольные"))];
                    form.radio(tr("Режим:"), &mut d.to_polar, &modes);
                }
            }
        }
        FilterKind::Lens => {
            form.slider_f64(tr("Радиус:"), &mut f.lens_radius, 1.0, 100.0, false, 0, 1.0, " px");
            let selected = if f.lens_sides < 3 { tr("Круг").to_string() } else { trf("{0} угла", &[&f.lens_sides]) };
            form.combo(tr("Форма бликов:"), &selected, |ui| {
                let mut ch = false;
                ch |= ui.selectable_value(&mut f.lens_sides, 0, tr("Круг")).changed();
                for n in 3..=8u32 {
                    ch |= ui.selectable_value(&mut f.lens_sides, n, trf("{0} угла", &[&n])).changed();
                }
                ch
            });
            form.slider_f64(tr("Яркость бликов:"), &mut f.lens_highlight, 0.0, 1.0, false, 2, 0.0, "");
        }
        FilterKind::Sharpen | FilterKind::SharpenMore => {
            form.note(tr("Без настроек — OK применяет."));
        }
        FilterKind::Aberration => {
            let modes: [(bool, &str); 2] = [(true, tr("По кругу")), (false, tr("Сдвигом"))];
            form.radio(tr("Режим:"), &mut f.ca_radial, &modes);
            form.slider_f64(tr("Сила:"), &mut f.ca_px, 0.0, 50.0, false, 0, 1.0, " px");
            if !f.ca_radial {
                form.slider_f64(tr("Угол:"), &mut f.ca_angle, 0.0, 360.0, false, 0, 1.0, "°");
            }
        }
        FilterKind::Noise => {
            let modes: [(bool, &str); 2] = [(false, tr("Серый")), (true, tr("Цветной"))];
            form.radio(tr("Режим:"), &mut f.noise_color, &modes);
            form.slider_f64(tr("Сила:"), &mut f.noise_amount, 0.0, 1.0, false, 2, 0.0, "");
        }
        FilterKind::Mosaic => {
            let mut tile = f.tile as i32;
            if form.slider_i32(tr("Размер плитки:"), &mut tile, 2..=200, " px") {
                f.tile = tile.clamp(2, 200) as u32;
            }
        }
        FilterKind::Crystallize => {
            let mut cell = f.cell as i32;
            if form.slider_i32(tr("Размер ячейки:"), &mut cell, 2..=200, " px") {
                f.cell = cell.clamp(2, 200) as u32;
            }
            form.slider_f64(tr("Разброс:"), &mut f.randomness, 0.0, 1.0, false, 2, 0.0, "");
            form.check(tr("Бесшовно"), &mut f.tiling);
        }
        FilterKind::RetroFilm => {
            let presets: [(u8, &str); 3] = [(0, tr("Винтаж")), (1, tr("Современный")), (2, tr("Тёплый"))];
            form.radio(tr("Пресет:"), &mut f.retro.preset, &presets);
            let effects: [(u8, &str); 4] = [(0, tr("Нет")), (1, tr("Сепия")), (2, tr("Засветка")), (3, tr("Сепия и засветка"))];
            form.radio(tr("Эффект:"), &mut f.retro.effect, &effects);
            form.slider_f64(tr("Сила:"), &mut f.retro.intensity, 0.0, 1.0, false, 2, 0.0, "");
            form.slider_f64(tr("Шум:"), &mut f.retro.noise, 0.0, 1.0, false, 2, 0.0, "");
        }
        FilterKind::Perlin => {
            form.slider_f64(tr("Масштаб:"), &mut f.perlin.scale, 2.0, 1000.0, true, 0, 1.0, " px");
            form.slider_f64(tr("Амплитуда:"), &mut f.perlin.amplitude, 0.0, 2.0, false, 2, 0.0, "");
            form.slider_f64(tr("Ослабление:"), &mut f.perlin.attenuation, 0.0, 1.0, false, 2, 0.0, "");
            let mut rep = f.perlin.repetition as i32;
            if form.slider_i32(tr("Повторения:"), &mut rep, 1..=10, "") {
                f.perlin.repetition = rep.clamp(1, 10) as u32;
            }
            form.pair_f64(tr("Сдвиг:"), &mut f.perlin.offset, "X ", "Y ", -100000.0, 100000.0);
            form.note(tr("Узор заменяет содержимое слоя — лучше на пустом слое."));
        }
        FilterKind::LineWidth => {
            let acts: [(bool, &str); 2] = [(false, tr("Сузить")), (true, tr("Утолщить"))];
            form.radio(tr("Действие:"), &mut f.thicken, &acts);
            let mut wpx = f.width_px as i32;
            if form.slider_i32(tr("На сколько:"), &mut wpx, 1..=20, " px") {
                f.width_px = wpx.clamp(1, 20) as u32;
            }
        }
        FilterKind::Levels => {
            let l = &mut f.levels;
            let mut ib = l.in_black as i32;
            if form.slider_i32(tr("Вход, чёрное:"), &mut ib, 0..=254, "") {
                l.in_black = ib.clamp(0, 254) as u8;
            }
            let mut iw = l.in_white as i32;
            if form.slider_i32(tr("Вход, белое:"), &mut iw, 1..=255, "") {
                l.in_white = iw.clamp(1, 255) as u8;
            }
            form.slider_f64(tr("Гамма:"), &mut l.gamma, 0.1, 10.0, true, 2, 0.01, "");
            let mut ob = l.out_black as i32;
            if form.slider_i32(tr("Выход, чёрное:"), &mut ob, 0..=255, "") {
                l.out_black = ob.clamp(0, 255) as u8;
            }
            let mut ow = l.out_white as i32;
            if form.slider_i32(tr("Выход, белое:"), &mut ow, 0..=255, "") {
                l.out_white = ow.clamp(0, 255) as u8;
            }
        }
        FilterKind::Curves => {
            form.custom(tr("Кривая:"), 330.0, |ui, s| {
                let mut ch = sai_ui::curve_editor(ui, &mut f.curve, 160.0);
                ui.add_space(4.0 * s);
                if crate::dialog_form::inline_button(ui, tr("Прямая"), s) {
                    f.curve = Default::default();
                    ch = true;
                }
                ch
            });
        }
        FilterKind::Median => {
            let mut r = f.median_r as i32;
            if form.slider_i32(tr("Радиус:"), &mut r, 1..=5, " px") {
                f.median_r = r.clamp(1, 5) as u32;
            }
        }
        FilterKind::Dust => {
            let mut size = f.dust_size as i32;
            if form.slider_i32(tr("Размер пыли:"), &mut size, 1..=400, "") {
                f.dust_size = size.clamp(1, 400) as u32;
            }
            let modes: [(u8, &str); 4] = [
                (0, tr("Убрать пыль с прозрачного")),
                (1, tr("Убрать пыль с белого фона")),
                (2, tr("Залить дырки цветом вокруг")),
                (3, tr("Залить дырки основным цветом")),
            ];
            form.radio(tr("Режим:"), &mut f.dust_mode, &modes);
        }
        FilterKind::Unsharp => {
            form.slider_f64(tr("Радиус:"), &mut f.radius, 0.1, 50.0, false, 1, 0.1, " px");
            let mut pct = (f.amount * 100.0).round() as i32;
            if form.slider_i32(tr("Сила:"), &mut pct, 1..=500, " %") {
                f.amount = pct.clamp(1, 500) as f64 / 100.0;
            }
            let mut th = f.threshold as i32;
            if form.slider_i32(tr("Порог:"), &mut th, 0..=255, "") {
                f.threshold = th.clamp(0, 255) as u8;
            }
        }
    }
}

/// Замер кадров во время штриха (`PAINT_FRAMES`): длительность кадров и счёта штриха, мс.


#[derive(Default)]
struct FrameStats {
    frames: Vec<f32>,
    /// Интервалы между началами кадров (включая ожидание vsync/показ), мс.
    gaps: Vec<f32>,
    paint: Vec<f32>,
    cur_paint: f32,
    moves: usize,
    /// Сумма за штрих: пересчёт плиток и подготовка текстур, мс.
    render: f32,
    /// Пересчёт плиток в последнем кадре (для `renders` — только кадры штриха).
    last_render: f32,
    renders: Vec<f32>,
    upload: f32,
    add: f32,
}

/// Кружок кисти/пипетка, который рисуется в самом конце кадра, после пересчёта плиток и
/// всех панелей: так положение указателя читается максимально поздно, и круг не отстаёт
/// от пера на всю длительность кадра.
struct CursorEnd {
    rect: Rect,
    pointer: Option<Pos2>,
    touch: Option<Pos2>,
    picking: bool,
}

/// Кадр идёт, пока жив: при выходе из `update` пишет длительность, если рисуется штрих.
struct FrameTimer(std::rc::Rc<std::cell::RefCell<FrameStats>>, Instant, f32);

thread_local! {
    static LAST_UPDATE_AT: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Отметка начала кадра; возвращает интервал от предыдущего начала (0 на первом кадре).
fn frame_gap_mark(now: Instant) -> f32 {
    LAST_UPDATE_AT.with(|c| {
        let prev = c.replace(Some(now));
        prev.map_or(0.0, |p| now.saturating_duration_since(p).as_secs_f32() * 1000.0)
    })
}

impl Drop for FrameTimer {
    fn drop(&mut self) {
        let mut s = self.0.borrow_mut();
        let paint = std::mem::take(&mut s.cur_paint);
        s.frames.push(self.1.elapsed().as_secs_f32() * 1000.0);
        if self.2 > 0.0 && self.2 < 1000.0 {
            s.gaps.push(self.2);
        }
        s.paint.push(paint);
        let last = s.last_render;
        s.renders.push(last);
    }
}

/// Предпросмотр фильтра, который считается в фоне: номер настроек и ответ потока.
struct FilterJob {
    gen: u64,
    /// Пиксели и точны ли они: предпросмотр с видеокарты — нет, для файла считает процессор.
    rx: std::sync::mpsc::Receiver<(paint_core::tile::ColorMap, bool)>,
    /// Точный пересчёт уже показанного предпросмотра: новые настройки его не ждут.
    refine: bool,
}

/// «Помощь → Настройки…», как Options в SAI 2017, плюс память истории и копия для восстановления.
#[derive(Clone, Copy, PartialEq)]
struct Options {
    /// Двойной щелчок по слою открывает его свойства.
    dbl_props: bool,
    /// Колесо мыши масштабирует наоборот.
    swap_zoom: bool,
    /// Esc — навигация вида: короткий тап возвращает угол, двойной переключает вписанный
    /// масштаб и 100 %, удержание с мышью даёт масштаб/поворот без рисования.
    esc_nav: bool,
    /// Клавиши размера кисти меняют его на четверть, а не по списку размеров.
    size_relative: bool,
    /// Удержание клавиши инструмента, цвета или функции (зеркало вида, «не замечать линейку»,
    /// прямая линия) дольше `spring_ms` — временное переключение до отпускания (shift behavior).
    spring_tools: bool,
    spring_color: bool,
    spring_funcs: bool,
    spring_ms: u32,
    /// Повторное нажатие клавиши того же инструмента возвращает прежний.
    duplex_revert: bool,
    /// Ctrl + перетаскивание не двигает слой столько мс после сочетания с модификатором.
    move_guard_ms: u32,
    /// Память истории до переноса шагов на диск, МБ; копия для восстановления — раз в N минут.
    history_mb: u32,
    recovery_min: u32,
    /// Кривая нажима пера (прямая — нажим как есть).
    pressure_curve: paint_core::curve::PressureCurve,
    /// Правый щелчок по холсту — палитра у курсора (недавние цвета, образцы, кисти).
    popup_palette: bool,
    /// PSD и PSB — 16 бит на канал (с профилем sRGB) вместо 8.
    psd16: bool,
    /// PSD и PSB: слои с режимами SAI (их нет в PSD) — обычными слоями с готовым видом.
    psd_exact: bool,
    /// «Минимальный нажим для мазка» (SAI 2024+): слабее — перо не рисует, сильнее — нажим
    /// отсчитывается от этого порога. 0..0.9.
    min_pressure: f32,
    /// Средняя и правая кнопки над холстом — у пера это обычно две его кнопки:
    /// 0 — ничего (правая: палитра, если она включена), 1 — рука, 2 — пипетка, 3 — палитра у
    /// курсора, 4 — отменить.
    btn_middle: u8,
    btn_right: u8,
    /// Windows: брать перо через WinTab, если драйвер его даёт (иначе — Windows Ink). Пока
    /// выключено по умолчанию: на настоящем планшете ещё не проверено.
    wintab: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { dbl_props: true, swap_zoom: false, esc_nav: true, size_relative: false, spring_tools: false, spring_color: false, spring_funcs: false, spring_ms: 250, duplex_revert: false, move_guard_ms: 300, history_mb: 1024, recovery_min: 3, pressure_curve: paint_core::curve::PressureCurve::default(), popup_palette: false, psd16: false, psd_exact: false, min_pressure: 0.0, wintab: false, btn_middle: 1, btn_right: 0 }
    }
}

/// Что вернуть, когда отпустят удерживаемую клавишу (временное переключение).
#[derive(Clone, Copy)]
enum SpringUndo {
    Tool(Tool, usize),
    Color,
    Flip,
    IgnoreRuler,
    Straight,
}

/// Черновик (Scratch Pad в SAI): маленький белый холст на панели цвета — рисовать текущей
/// кистью, чтобы смешать цвет, и брать с него цвет (Alt + щелчок или правая кнопка).
struct ScratchPad {
    doc: Document,
    live: Option<LiveStroke>,
    tex: Option<egui::TextureHandle>,
    dirty: bool,
    /// Физических пикселей экрана на точку интерфейса: черновик рисуется в пикселях экрана, как
    /// в SAI (при масштабе Windows 125–150 % иначе картинка растягивается и теряет чёткость).
    scale: f32,
}

impl ScratchPad {
    /// Размер в точках интерфейса.
    const W: u32 = 220;
    const H: u32 = 110;

    fn new(scale: f32) -> Self {
        let (w, h) = ((Self::W as f32 * scale).round() as u32, (Self::H as f32 * scale).round() as u32);
        Self { doc: Document::new(w.max(1), h.max(1)), live: None, tex: None, dirty: true, scale }
    }
}

/// Полноразмерные сведённые плитки 64×64 (RGBA, 16 КБ) для повторного показа на других
/// уровнях детализации: при смене масштаба плитка не пересчитывается заново, а только
/// усредняется. Инвалидация идёт теми же ключами, что и у экранных плиток.
/// Преобразовать полноразмерные RGBA-байты плитки 64×64 в точки экранного уровня `level`
/// (целочисленное среднее k×k, как раньше делал decode_bytes).
fn decode_tile_level(bytes: &[u8], level: u32) -> Vec<Color32> {
    if level == 0 {
        let mut out = Vec::with_capacity((TILE * TILE) as usize);
        for p in bytes.chunks_exact(4) {
            out.push(Color32::from_rgb(p[0], p[1], p[2]));
        }
        out
    } else {
        let (k, cs) = (1usize << level, (TILE >> level) as usize);
        let n = (k * k) as u32;
        let t = TILE as usize;
        let mut out = vec![Color32::TRANSPARENT; cs * cs];
        // Обход построчно: каждая строка исходника читается один раз подряд, суммы
        // копятся по столбцам выходной строки (целые — порядок сложения на результат не влияет).
        let mut acc = vec![[0u32; 3]; cs];
        for y in 0..cs {
            for a in acc.iter_mut() {
                *a = [0, 0, 0];
            }
            for yy in 0..k {
                let row = &bytes[(y * k + yy) * t * 4..(y * k + yy + 1) * t * 4];
                for x in 0..cs {
                    let base = x * k * 4;
                    let a = &mut acc[x];
                    for xx in 0..k {
                        let i = base + xx * 4;
                        a[0] += row[i] as u32;
                        a[1] += row[i + 1] as u32;
                        a[2] += row[i + 2] as u32;
                    }
                }
            }
            for x in 0..cs {
                let a = acc[x];
                out[y * cs + x] = Color32::from_rgb((a[0] / n) as u8, (a[1] / n) as u8, (a[2] / n) as u8);
            }
        }
        out
    }
}

/// Полноразмерная базовая плитка `px` (без холстовой текстуры «小p») → точки экранного
/// уровня: при активной «小p» сначала накладываем текстуру и шашку, как при обычном выводе.
fn decode_screen_tile(doc: &Document, k: Key, px: &[u8], level: u32) -> Vec<Color32> {
    if doc.canvas_paper_active() {
        let full = doc.canvas_paper_display_bytes(k, px);
        decode_tile_level(&full, level)
    } else {
        decode_tile_level(px, level)
    }
}

/// Вложить готовый блок точки уровня `level` в карту экранных плиток.
fn insert_display_block(map: &mut DisplayMap, level: u32, key: Key, block: &[Color32]) {
    let span = DT << level;
    let dkey = ((key.0 * TILE).div_euclid(span), (key.1 * TILE).div_euclid(span));
    let (ox, oy) = ((key.0 * TILE - dkey.0 * span) >> level, (key.1 * TILE - dkey.1 * span) >> level);
    let cs = if level == 0 { TILE as usize } else { (TILE >> level) as usize };
    let tile = map.entry(dkey).or_insert_with(|| DisplayTile {
        pixels: vec![Color32::TRANSPARENT; (DT * DT) as usize],
        texture: None,
        gpu: None,
        dirty: 0,
        options: None,
        shown: HashSet::new(),
    });
    for y in 0..cs {
        let dst = ((oy + y as i32) * DT + ox) as usize;
        tile.pixels[dst..dst + cs].copy_from_slice(&block[y * cs..y * cs + cs]);
    }
    tile.dirty |= 1 << ((oy / TILE) * SUB + ox / TILE);
    tile.shown.insert(key);
}

#[derive(Default)]
struct FullTileCache {
    map: HashMap<Key, (std::sync::Arc<Vec<u8>>, u64)>,
    clock: u64,
}

const FULL_CACHE_TILES: usize = 4096;

impl FullTileCache {
    fn new() -> Self {
        Self { map: HashMap::new(), clock: 0 }
    }
    fn get(&mut self, key: Key) -> Option<std::sync::Arc<Vec<u8>>> {
        let e = self.map.get_mut(&key)?;
        self.clock += 1;
        e.1 = self.clock;
        Some(e.0.clone())
    }
    fn insert(&mut self, key: Key, px: std::sync::Arc<Vec<u8>>) {
        self.clock += 1;
        self.map.insert(key, (px, self.clock));
        if self.map.len() > FULL_CACHE_TILES {
            // Освобождаем пачкой, чтобы не сканировать таблицу на каждой вставке.
            let mut age: Vec<(u64, Key)> = self.map.iter().map(|(&k, (_, c))| (*c, k)).collect();
            age.sort_unstable();
            let drop = self.map.len().saturating_sub(FULL_CACHE_TILES * 7 / 8);
            for &(_, k) in age.iter().take(drop) {
                self.map.remove(&k);
            }
        }
    }
    fn remove(&mut self, key: &Key) {
        self.map.remove(key);
    }
    fn clear(&mut self) {
        self.map.clear();
    }
}

/// Показ холста, который переживает переключение вкладок: экранные плитки с готовыми
/// текстурами, очередь, миниатюры и навигатор. При возврате на вкладку всё уже готово —
/// ни пересчёта плиток, ни загрузки текстур заново.
struct CanvasCache {
    display: DisplayMap,
    full_tiles: FullTileCache,
    /// Готовые карты экранных плиток других уровней LOD (пирамида масштабов).
    level_maps: HashMap<u32, DisplayMap>,
    disp_level: u32,
    disp_fallback: Option<u32>,
    disp_evicted: HashSet<(i32, i32)>,
    queue: VecDeque<Key>,
    queued: HashSet<Key>,
    thumbs: HashMap<Vec<usize>, egui::TextureHandle>,
    nav: Option<(f32, [usize; 2], Vec<Color32>, egui::TextureHandle)>,
    nav_dirty: HashSet<Key>,
    hold: Option<Instant>,
}

impl CanvasCache {
    fn new() -> Self {
        Self {
            display: HashMap::new(),
            full_tiles: FullTileCache::new(),
            level_maps: HashMap::new(),
            disp_level: 0,
            disp_fallback: None,
            disp_evicted: HashSet::new(),
            queue: VecDeque::new(),
            queued: HashSet::new(),
            thumbs: HashMap::new(),
            nav: None,
            nav_dirty: HashSet::new(),
            hold: None,
        }
    }
}

/// Холст во вкладке, пока он не активен (у активного эти поля — в `PaintApp`).
struct Tab {
    doc: Document,
    file: Option<PathBuf>,
    ruler: ruler::Ruler,
    notes: Vec<String>,
    zoom: f32,
    offset: Vec2,
    selected: Vec<usize>,
    dirty: bool,
    had_vectors: bool,
    view_angle: f32,
    view_flip: bool,
    rec: Option<paint_formats::record::Recorder>,
    cache: CanvasCache,
    cache_clock: u64,
    fit_pending: bool,
}

impl Tab {
    fn title(&self) -> String {
        self.file.as_ref().and_then(|f| f.file_name()).map_or_else(|| untitled_name("psd"), |n| n.to_string_lossy().into_owned())
    }
}

/// Плавающий вид холста («New Floating View» в SAI): свои масштаб, сдвиг, поворот и зеркало.
#[derive(Clone, Copy)]
struct FloatView {
    zoom: f32,
    offset: Vec2,
    angle: f32,
    flip: bool,
}

/// Вкладка внизу — вид холста: у одного холста может быть несколько («Новый вид» в SAI), у
/// каждого свои масштаб, сдвиг, поворот и зеркало.
#[derive(Clone, Copy)]
struct TabView {
    canvas: usize,
    view: FloatView,
}

/// Меню «Окно», как в SAI 2017.
#[derive(Clone, Copy, PartialEq)]
struct WindowOpts {
    ui_scale: f32,
    /// Цвет и инструменты справа (по умолчанию слева).
    tools_right: bool,
    /// Навигатор и слои справа (по умолчанию справа).
    layers_right: bool,
    fullscreen: bool,
    /// Tab: спрятать панели, оставить холст.
    panels_hidden: bool,
    dot_cursor: bool,
    brush_circle: bool,
    /// Список размеров кисти: только числа (без кружков) и под настройками кисти
    /// (по умолчанию список показывается над настройками кисти, как в SAI 2).
    size_numbers: bool,
    size_list_bottom: bool,
    /// Режим ползунков HSV: 0 — V-HSV (как SAI по умолчанию), 1 — HSL, 2 — HSV.
    hsv_mode: u8,
    /// Размер образцов: 0 — маленький (10 px), 1 — средний (12), 2 — большой (14, по умолчанию).
    swatch_size: u8,
    /// «Окно → Показать» (как в SAI): навигатор, слои, цвет, инструменты, быстрая панель,
    /// вкладки видов, строка состояния.
    show: [bool; 7],
    /// «Окно → Отдельные панели» (Separate User Interface Panel в SAI): навигатор, слои, цвет,
    /// инструменты — каждая в своём окне (номера — как у `show`).
    separate: [bool; 4],
    /// Стыкуемые панели (как в Clip Studio) вместо двух колонок SAI.
    dock: bool,
}

impl Default for WindowOpts {
    fn default() -> Self {
        Self { ui_scale: 1.0, tools_right: false, layers_right: false, fullscreen: false, panels_hidden: false, dot_cursor: false, brush_circle: true, size_numbers: false, size_list_bottom: false, hsv_mode: 0, swatch_size: 2, show: [true; 7], separate: [false; 4], dock: false }
    }
}

/// Окно «Обводка…» слоя (как в SAI 2017): ширина 1–25, внутри / по центру / снаружи.
struct OutlineDialog {
    path: Vec<usize>,
    original: paint_core::tile::ColorMap,
    width: u32,
    /// 0 — внутри, 1 — по центру, 2 — снаружи.
    position: u8,
    canvas_edges: bool,
    preview: bool,
    dirty: bool,
}

impl OutlineDialog {
    /// На сколько наружу и внутрь.
    fn spread(&self) -> (u32, u32) {
        match self.position {
            0 => (0, self.width),
            1 => (self.width / 2, self.width.div_ceil(2)),
            _ => (self.width, 0),
        }
    }
}

/// Окно «Расширить/Сузить выделение…» (как в SAI 2017: 1–25 px, предпросмотр).
struct GrowDialog {
    grow: bool,
    n: u32,
    preview: bool,
    original: paint_core::selection::Selection,
    dirty: bool,
}

/// Настройки инструмента «Градиент» (как в SAI 2017).
#[derive(Clone, Copy, PartialEq, Default)]
struct GradientOpts {
    circle: bool,
    to_transparent: bool,
    reverse: bool,
    s_curve: bool,
}

/// Градиент до OK: концы можно двигать, настройки — менять (как в SAI).
struct GradientEdit {
    path: Vec<usize>,
    original: paint_core::tile::ColorMap,
    g: paint_core::filters::Gradient,
    /// Какой конец тянут: 0 — начало, 1 — конец.
    drag: Option<u8>,
    dirty: bool,
}

/// Диалог изменения холста.
struct CanvasDialog {
    resample: bool,
    size: [u32; 2],
    keep_ratio: bool,
    mode: paint_core::resample::Mode,
    anchor: (u8, u8),
}

/// Окно библиотеки кистей (как панель пресетов Krita, палитра материалов CSP, кисти Photoshop):
/// разделы слева, поиск и размер карточек сверху, карточки с образцом мазка.
struct LibWindow {
    open: bool,
    filter: library::Filter,
    search: String,
    /// Ширина карточки, точек.
    card: f32,
    list: bool,
    sel: Option<String>,
    /// Отдельным окном системы (иначе — внутри главного) и поверх других окон.
    separate: bool,
    on_top: bool,
    rename: Option<String>,
    tag: String,
    /// Когда окно открылось: первые полторы секунды оно поднимается наверх (главное окно при
    /// запуске появляется позже и иначе закрывает его).
    shown: Option<std::time::Instant>,
}

impl Default for LibWindow {
    fn default() -> Self {
        Self { open: false, filter: library::Filter::All, search: String::new(), card: 150.0, list: false, sel: None, separate: true, on_top: false, rename: None, tag: String::new(), shown: None }
    }
}

/// Окно «Пресеты»: свои пресеты из папки `presets`, встроенные виды инструментов, образцы
/// мазков для карточек и поля правки имени.
struct PresetsUi {
    open: bool,
    /// Выбранный пресет (id): его применяют, обновляют и выгружают.
    sel: Option<String>,
    /// Новый пресет: имя в окне ввода (`None` — окно закрыто).
    ask_new: Option<String>,
    /// Правка имени: id и текст.
    rename: Option<(String, String)>,
    /// Встроенные пресеты — виды инструментов по умолчанию.
    builtin: Vec<presets::Preset>,
    /// Образцы мазков для карточек (по id пресета).
    tex: HashMap<String, egui::TextureHandle>,
    /// Вид карточек: `true` — плитки с именем и значком вида (по умолчанию),
    /// `false` — полосы образцов мазка, как было в первом варианте панели.
    names: bool,
    /// Высота списка, выставленная перетаскиванием нижней кромки (`None` — по содержимому).
    h: Option<f32>,
    /// Фактическая высота списка в прошлом кадре — от неё идёт отсчёт при перетаскивании.
    cur_h: f32,
    /// Вкладка списка: 0 — обычные кисти, 1 — двоичные (画笔 / 二值笔),
    /// 2 — свои пресеты (保存/导入/导出 только здесь).
    tab: u8,
}

impl Default for PresetsUi {
    fn default() -> Self {
        // Панель показывается при первом запуске; закрыли — запомнится.
        Self { open: true, sel: None, ask_new: None, rename: None, builtin: presets::builtin(), tex: HashMap::new(), names: true, h: None, cur_h: 108.0, tab: 0 }
    }
}

/// Образец мазка пресета как текстура egui (читается из файла один раз).
fn preset_texture(tex: &mut HashMap<String, egui::TextureHandle>, ctx: &egui::Context, store: &presets::Store, p: &presets::Preset) -> Option<egui::TextureHandle> {
    if let Some(t) = tex.get(&p.id) {
        return Some(t.clone());
    }
    let (w, h, rgba) = store.preview(p)?;
    let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    let t = ctx.load_texture(format!("preset-{}", p.id), img, egui::TextureOptions::LINEAR);
    tex.insert(p.id.clone(), t.clone());
    Some(t)
}

/// Имя файла из названия пресета: без путей и запретных в Windows знаков.
fn safe_file_stem(name: &str) -> String {
    let out: String = name
        .chars()
        .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect();
    let out = out.trim().trim_end_matches('.').trim();
    let out: String = out.chars().take(64).collect();
    if out.is_empty() { String::from("preset") } else { out }
}

/// Окно «Менеджер ресурсов»: раздел (`None` — наборы образцов), выбранный ресурс, поля ввода.
#[derive(Default)]
struct AssetsWindow {
    kind: Option<assets::Kind>,
    sel: Option<String>,
    name: String,
    group: String,
    image: Option<assets::ImageType>,
    confirm_delete: bool,
}

/// «Срезать крючки» (Anti-Hook): точки мазка придерживаются на длину крючка — в начале, пока
/// не ясно, был ли крючок, и в конце, чтобы при отрыве пера срезать загиб.
struct HookBuf {
    /// Длина крючка в точках холста.
    range: f32,
    start_done: bool,
    buf: Vec<InputPoint>,
    /// Уже отданные точки (последние ~2 длины крючка) — по ним видно основное направление.
    done: Vec<InputPoint>,
}

fn path_len(pts: &[InputPoint]) -> f32 {
    pts.windows(2).map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y)).sum()
}

/// Режим трансформации, как в панели SAI 2017: Freeform, Resize, Deform, Rotate.
#[derive(Clone, Copy, PartialEq, Default)]
enum TransformKind {
    /// Всё: стороны и углы — размер, снаружи — поворот, Ctrl + угол — деформация.
    #[default]
    Free,
    /// Только размер и сдвиг.
    Resize,
    /// Углы двигаются по отдельности без Ctrl.
    Deform,
    /// Только поворот и сдвиг.
    Rotate,
    /// Деформация сеткой (SAI 2 Alpha 2026): узлы тянут картинку мягко.
    Lattice,
    /// Деформация сеткой: картинка проходит через узлы.
    Mesh,
}

impl TransformKind {
    fn grid(self) -> Option<paint_core::gridwarp::GridKind> {
        match self {
            TransformKind::Lattice => Some(paint_core::gridwarp::GridKind::Lattice),
            TransformKind::Mesh => Some(paint_core::gridwarp::GridKind::Mesh),
            _ => None,
        }
    }
}

/// За какую часть рамки трансформации тянут.
#[derive(Clone, Copy, PartialEq)]
enum Handle {
    Move,
    Rotate,
    /// Угол или середина стороны: −1 / 0 / +1 по осям рамки.
    Scale(i8, i8),
    /// Угол свободной деформации (0 — левый верхний, далее по часовой).
    Corner(usize),
    /// Узел сетки деформации (по строкам).
    Node(usize),
}

/// Идёт трансформация (Ctrl+T). Рамка — прямоугольник источника `src`, переведённый в
/// «местные» края `l, r, t, b` (от центра источника), повёрнутый на `angle` и сдвинутый на `shift`.
struct Transform {
    path: Vec<usize>,
    original: paint_core::tile::ColorMap,
    /// Маска слоя до трансформации — трансформируется вместе со слоем.
    orig_mask: Option<paint_core::tile::MaskMap>,
    orig_sel: paint_core::selection::Selection,
    src: [f64; 4],
    edges: [f64; 4],
    angle: f64,
    shift: [f64; 2],
    drag: Option<(Handle, Vec2)>,
    mode: paint_core::resample::Mode,
    dirty: bool,
    /// Свободная деформация: углы рамки на холсте (левый верхний, правый верхний, правый нижний,
    /// левый нижний); `None` — обычная рамка.
    quad: Option<[Vec2; 4]>,
    /// Доля перспективы свободной деформации, 0..=1 (0 — билинейно, как SAI по умолчанию).
    perspective: f64,
    /// Деформация сеткой («Решётка», «Сетка»); `None` — рамка.
    grid: Option<paint_core::gridwarp::GridWarp>,
}

impl Transform {
    /// Отображение источника в результат: обычная рамка — аффинно, свободная — перспективой.
    fn warp(&self) -> paint_core::selection::Warp {
        use paint_core::selection::Warp;
        match self.quad {
            None => Warp::Affine(self.matrix()),
            Some(q) => Warp::Quad { src: self.src, quad: q.map(|p| [p.x as f64, p.y as f64]), perspective: self.perspective },
        }
    }

    /// Рамка ещё не тронута (сетку можно ставить прямо на источник).
    fn untouched(&self) -> bool {
        let [x0, y0, x1, y1] = self.src;
        let [cx, cy] = self.center();
        self.quad.is_none() && self.angle == 0.0 && self.shift == [0.0, 0.0] && self.edges == [x0 - cx, y0 - cy, x1 - cx, y1 - cy]
    }

    /// Углы рамки на холсте по часовой, начиная с левого верхнего.
    fn corners(&self) -> [Vec2; 4] {
        if let Some(g) = &self.grid {
            let (c, r) = (g.cols, g.rows);
            return [g.point(0, 0), g.point(c, 0), g.point(c, r), g.point(0, r)].map(|p| Vec2::new(p[0] as f32, p[1] as f32));
        }
        match self.quad {
            Some(q) => q,
            None => {
                let [l, t, r, b] = self.edges;
                [self.world(l, t), self.world(r, t), self.world(r, b), self.world(l, b)]
            }
        }
    }

    /// Ручки на холсте.
    fn handle_points(&self) -> Vec<(Handle, Vec2)> {
        if let Some(g) = &self.grid {
            return g.points.iter().enumerate().map(|(i, p)| (Handle::Node(i), Vec2::new(p[0] as f32, p[1] as f32))).collect();
        }
        match self.quad {
            Some(q) => (0..4).map(|i| (Handle::Corner(i), q[i])).collect(),
            None => self.handles().into_iter().map(|(h, u, v)| (h, self.world(u, v))).collect(),
        }
    }

    /// Точка внутри рамки.
    fn contains(&self, p: Vec2) -> bool {
        let c = self.corners();
        let side = |a: Vec2, b: Vec2| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        let s: Vec<f32> = (0..4).map(|i| side(c[i], c[(i + 1) % 4])).collect();
        s.iter().all(|&v| v >= 0.0) || s.iter().all(|&v| v <= 0.0)
    }
    fn center(&self) -> [f64; 2] {
        [(self.src[0] + self.src[2]) / 2.0, (self.src[1] + self.src[3]) / 2.0]
    }

    /// Матрица: точка источника → точка результата.
    fn matrix(&self) -> [f64; 6] {
        let [x0, y0, x1, y1] = self.src;
        let [l, t, r, b] = self.edges;
        let su = (r - l) / (x1 - x0).max(1e-9);
        let sv = (b - t) / (y1 - y0).max(1e-9);
        let (ou, ov) = (l - x0 * su, t - y0 * sv);
        let (s, c) = self.angle.sin_cos();
        let [cx, cy] = self.center();
        [c * su, -s * sv, c * ou - s * ov + cx + self.shift[0], s * su, c * sv, s * ou + c * ov + cy + self.shift[1]]
    }

    /// Точка рамки по местным координатам (u, v) → холст.
    fn world(&self, u: f64, v: f64) -> Vec2 {
        let (s, c) = self.angle.sin_cos();
        let [cx, cy] = self.center();
        Vec2::new((cx + self.shift[0] + c * u - s * v) as f32, (cy + self.shift[1] + s * u + c * v) as f32)
    }

    /// Точка холста → местные координаты рамки.
    fn local(&self, p: Vec2) -> [f64; 2] {
        let (s, c) = self.angle.sin_cos();
        let [cx, cy] = self.center();
        let (dx, dy) = (p.x as f64 - cx - self.shift[0], p.y as f64 - cy - self.shift[1]);
        [c * dx + s * dy, -s * dx + c * dy]
    }

    /// Ручки: (вид, местные координаты).
    fn handles(&self) -> Vec<(Handle, f64, f64)> {
        let [l, t, r, b] = self.edges;
        let (mx, my) = ((l + r) / 2.0, (t + b) / 2.0);
        vec![
            (Handle::Scale(-1, -1), l, t),
            (Handle::Scale(0, -1), mx, t),
            (Handle::Scale(1, -1), r, t),
            (Handle::Scale(1, 0), r, my),
            (Handle::Scale(1, 1), r, b),
            (Handle::Scale(0, 1), mx, b),
            (Handle::Scale(-1, 1), l, b),
            (Handle::Scale(-1, 0), l, my),
        ]
    }

    fn drag_to(&mut self, handle: Handle, from: Vec2, to: Vec2) {
        if let Some(g) = self.grid.as_mut() {
            match handle {
                Handle::Node(i) => {
                    if let Some(p) = g.points.get_mut(i) {
                        *p = [to.x as f64, to.y as f64];
                    }
                }
                _ => {
                    for p in g.points.iter_mut() {
                        p[0] += (to.x - from.x) as f64;
                        p[1] += (to.y - from.y) as f64;
                    }
                }
            }
            self.dirty = true;
            return;
        }
        if let Some(q) = self.quad.as_mut() {
            match handle {
                Handle::Corner(i) => q[i] = to,
                _ => {
                    for p in q.iter_mut() {
                        *p += to - from;
                    }
                }
            }
            self.dirty = true;
            return;
        }
        match handle {
            Handle::Corner(_) | Handle::Node(_) => {}
            Handle::Move => {
                self.shift[0] += (to.x - from.x) as f64;
                self.shift[1] += (to.y - from.y) as f64;
            }
            Handle::Rotate => {
                let [l, t, r, b] = self.edges;
                let mid = self.world((l + r) / 2.0, (t + b) / 2.0);
                let a0 = ((from.y - mid.y) as f64).atan2((from.x - mid.x) as f64);
                let a1 = ((to.y - mid.y) as f64).atan2((to.x - mid.x) as f64);
                self.angle += a1 - a0;
                // центр рамки остаётся на месте
                let after = self.world((l + r) / 2.0, (t + b) / 2.0);
                self.shift[0] += (mid.x - after.x) as f64;
                self.shift[1] += (mid.y - after.y) as f64;
            }
            Handle::Scale(hx, hy) => {
                let [u, v] = self.local(to);
                match hx {
                    -1 => self.edges[0] = u,
                    1 => self.edges[2] = u,
                    _ => {}
                }
                match hy {
                    -1 => self.edges[1] = v,
                    1 => self.edges[3] = v,
                    _ => {}
                }
            }
        }
        self.dirty = true;
    }
}

/// Идёт перемещение: исходные пиксели слоя и выделение, точка начала, текущий сдвиг.
/// Слой, который тянут в списке.
struct LayerDrag {
    path: Vec<usize>,
    /// Ширина строки — шире ярлык у курсора не бывает.
    width: f32,
}

/// Цвет подсказок перетаскивания слоя — темнее рамки выбранного, чтобы читалось сразу.
const DROP_INK: Color32 = Color32::from_rgb(70, 70, 190);

/// Подсказка, куда упадёт слой: полоса между строками или подсвеченная папка.
enum DropMark {
    Line(f32, f32, f32),
    Into(Rect),
}

struct MoveDrag {
    path: Vec<usize>,
    start: Vec2,
    original: paint_core::tile::ColorMap,
    orig_mask: Option<paint_core::tile::MaskMap>,
    orig_sel: paint_core::selection::Selection,
    offset: (i32, i32),
}

/// Выделение, которое сейчас тянут мышью или пером.
struct SelDrag {
    /// Точки в координатах холста: у прямоугольника — начало и текущая, у лассо — весь путь.
    points: Vec<Vec2>,
    mode: Combine,
    /// Обводка заливки лассо (а не выделения).
    fill: bool,
}

/// Правка допуска протяжкой по холсту (волшебная палочка и заливка): влево — меньше, вправо —
/// больше. Пока тянут, область пересчитывается и показывается сразу: у палочки — выделением,
/// у заливки — пикселями слоя; в историю попадает только итог, когда отпустят.
struct TolDrag {
    /// Экранный x нажатия: от него считается сдвиг.
    anchor: f32,
    /// Допуск при нажатии — к нему возвращаются, потянув назад.
    base: f32,
    /// Допуск, действующий сейчас.
    tol: u8,
    /// Волшебная палочка (`true`) или заливка.
    wand: bool,
    /// Точка холста и режим выделения (у палочки).
    at: (f32, f32),
    mode: Combine,
    /// Слой, по которому нажали.
    path: Vec<usize>,
    /// Снимок источника на момент нажатия: показ заливки не меняет то, по чему ищется область.
    src: paint_core::tile::ColorMap,
    /// Выделение до нажатия: каждое новое строится от него.
    sel_before: paint_core::selection::Selection,
    /// Показанная область и допуск, для которого она посчитана.
    area: Option<paint_core::tile::MaskMap>,
    shown: Option<u8>,
    /// Плитки слоя до показа заливки — вернуть при новом допуске и при отпускании.
    originals: HashMap<Key, Option<paint_core::tile::Tile<paint_core::pixel::Px>>>,
    /// Когда последний раз считали область (пересчёт не чаще 25 раз в секунду).
    last: f64,
    /// Сколько длился последний пересчёт: на большом холсте показ обновляется реже, но не
    /// подвешивает окно.
    cost: f64,
}

/// Инструмент рисования в сетке «кистей слоя», как у образца: кисть (`paint_brush::Brush` —
/// общая с мастерской) и своя клавиша.
#[derive(Clone)]
struct BrushTool {
    brush: paint_brush::Brush,
    /// Своя клавиша инструмента («Shortcut Key» в SAI).
    key: Option<keys::Binding>,
    /// «Запомнить настройки» (SAI 2020+): к ним можно вернуться.
    reserved: Option<paint_brush::Brush>,
    /// Настройки до последнего «Вернуть» — чтобы отменить возврат.
    before_restore: Option<paint_brush::Brush>,
    /// Группа инструментов (вкладка над сеткой, как в SAI 2020+).
    group: usize,
    /// Кисть из библиотеки (id) — чтобы не ставить её в сетку второй раз.
    lib_id: Option<String>,
}

impl std::ops::Deref for BrushTool {
    type Target = paint_brush::Brush;
    fn deref(&self) -> &paint_brush::Brush {
        &self.brush
    }
}

impl std::ops::DerefMut for BrushTool {
    fn deref_mut(&mut self) -> &mut paint_brush::Brush {
        &mut self.brush
    }
}

/// Новый инструмент сетки из вида.
trait NewTool {
    fn new_tool(self) -> BrushTool;
}

impl NewTool for ToolKind {
    fn new_tool(self) -> BrushTool {
        BrushTool { brush: self.new_brush(), key: None, reserved: None, before_restore: None, group: 0, lib_id: None }
    }
}

/// Параметры инструмента сетки из настроек (ключи с приставкой `prefix`, например `brush.3.`).
fn read_tool(b: &mut BrushTool, s: &settings::Settings, prefix: &str) {
    paint_brush::read(&mut b.brush, s, prefix)
}

/// Параметры инструмента сетки в настройки.
fn write_tool(b: &BrushTool, s: &mut settings::Settings, prefix: &str) {
    paint_brush::write(&b.brush, s, prefix)
}

impl BrushTool {
    /// Имя в ячейке: своё или имя вида на языке интерфейса.
    fn title(&self) -> String {
        self.custom.clone().unwrap_or_else(|| tr(self.name).to_string())
    }

    /// Полное имя: своё или вида («Карандаш», а не «Каранд.» из ячейки).
    fn full_name(&self) -> String {
        self.custom.clone().unwrap_or_else(|| tr(self.kind.label()).to_string())
    }
}

/// Окно параметров команды плагина: плагин, команда, значения полей.
type PluginAsk = (usize, usize, Vec<(String, f64)>);

/// Пункт меню «Плагины»: подпись, подсказка (имя плагина), плагин, команда.
type MenuItem = (String, String, usize, usize);

/// Имена файлов форм (`blotmap`), текстур (`brushtex`), щетин (`bristle`) и отпечатков (`tips`).
type GrainNames = (Vec<String>, Vec<String>, Vec<String>, Vec<String>);

/// Сетка по умолчанию — как у нового SAI 2017, плюс градиент.
fn brush_tools() -> Vec<BrushTool> {
    use ToolKind::*;
    let mut out: Vec<BrushTool> = [Pencil, AirBrush, Brush, Water, Marker, Eraser, SelPen, SelErs, Gradient, Liquify, Willow].map(ToolKind::new_tool).into();
    // вторая группа — двоичные, как вкладка Binary в SAI 2
    for k in [Binary, PixelPen, BinEraser, BinSelPen, BinSelErs, Bucket, EncloseFill] {
        let mut t = k.new_tool();
        t.group = 1;
        out.push(t);
    }
    out
}

/// Группы инструментов по умолчанию.
fn tool_groups() -> Vec<String> {
    vec![String::from(tr("Основные")), String::from(tr("Двоичные"))]
}

/// Вкладки инструментов из установленной SAI 2 (`custool/nrm`: «画具风», «Ver.1»…).
/// Каждая группа добавляется один раз; пустые группы и уже существующие имена пропускаются.
fn add_sai2_groups(brushes: &mut Vec<BrushTool>, groups: &mut Vec<String>) {
    let Some(dir) = paint_formats::sai2_tools::default_dir() else {
        return;
    };
    let Ok(lib) = paint_formats::sai2_tools::Library::load(&dir) else {
        return;
    };
    let mut tabs = lib.tab_groups();
    if tabs.is_empty() {
        tabs = lib.groups.iter().map(|g| g.id).collect();
    }
    for gid in tabs {
        let Some(group) = lib.groups.iter().find(|g| g.id == gid) else {
            continue;
        };
        if group.slots.is_empty() || groups.iter().any(|n| n == &group.name) {
            continue;
        }
        let read_tool = |id: u32| -> Option<String> {
            if let Ok(text) = std::fs::read_to_string(dir.join(format!("{id}.saitdat"))) {
                return Some(text);
            }
            // ячейка может ссылаться на другой инструмент через `.saitlnk` (`tarid`)
            let link = std::fs::read_to_string(dir.join(format!("{id}.saitlnk"))).ok()?;
            let values = paint_brush::sai2_tool::values(&link);
            let target = values.get("tarid")?.parse::<u32>().ok()?;
            std::fs::read_to_string(dir.join(format!("{target}.saitdat"))).ok()
        };
        let mut tools: Vec<(usize, paint_brush::Brush)> = group
            .slots
            .iter()
            .filter_map(|(slot, id)| {
                let text = read_tool(*id)?;
                let t = paint_brush::sai2_tool::parse(&text)?;
                let mut b = paint_brush::sai2_tool::to_brush(&t).ok()?;
                b.extra = "SAI 2".to_string();
                Some((*slot, b))
            })
            .collect();
        if tools.is_empty() {
            continue;
        }
        tools.sort_by_key(|(slot, _)| *slot);
        let index = groups.len();
        groups.push(group.name.clone());
        for (_, brush) in tools {
            brushes.push(BrushTool { brush, key: None, reserved: None, before_restore: None, group: index, lib_id: None });
        }
    }
}

/// Действие с ячейкой сетки инструментов (меню по правому щелчку).
#[derive(Clone, Copy, PartialEq)]
enum GridAction {
    Add(ToolKind),
    Duplicate,
    Delete,
    Property,
    /// Сохранить в файл кисти `.gsbrush`.
    Save,
    /// Запомнить настройки, вернуть запомненные, отменить возврат.
    Reserve,
    Restore,
    UndoRestore,
    /// Перенести в группу.
    ToGroup(usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum LayerAction {
    Duplicate,
    Delete,
    Clear,
    Merge,
    Transfer,
    Up,
    Down,
}

/// Число ячеек образцов цвета.
const SWATCHES: usize = 104;
/// Сколько недавних цветов помнить.
const RECENT_COLORS: usize = 16;


/// Масштабы в списке быстрой панели, %.
pub(crate) const ZOOMS: [f32; 14] = [
    6.25, 12.5, 25.0, 33.3, 50.0, 66.7, 100.0, 150.0, 200.0, 300.0, 400.0, 800.0, 1600.0, 3200.0,
];

struct DisplayTile {
    /// Готовые для текстуры точки (перевод из RGBA — в потоках пересчёта, не в кадре).
    pixels: Vec<Color32>,
    texture: Option<egui::TextureHandle>,
    /// Во время мазка плитку сводит видеокарта; эта текстура рисуется вместо `texture`,
    /// пока процессор не догонит изменения после поднятия пера.
    gpu: Option<gpu_live::GpuTileTex>,
    /// Какие кусочки TILE×TILE изменились с прошлой загрузки (бит на кусочек, строками): на
    /// видеокарту идут только они (`set_partial`), а не вся плитка.
    dirty: u64,
    /// Фильтр, с которым текстура загружена: сменился масштаб — загрузить заново.
    options: Option<egui::TextureOptions>,
    /// Плитки холста, уже лежащие в этой экранной плитке. По ним видно, какие места вида
    /// ещё не сведены и их надо поставить в очередь (при панораме, смене уровня, правках).
    shown: HashSet<Key>,
}

/// Экранные плитки одного уровня детализации.
type DisplayMap = HashMap<(i32, i32), DisplayTile>;

/// Кусочков TILE×TILE в стороне экранной плитки.
const SUB: i32 = DT / TILE;

/// Сколько экранных плиток держать (по 256 КБ в памяти и на видеокарте): больше — далёкие от
/// вида выбрасываются.
const DISPLAY_BUDGET: usize = 1536;

/// Ответ большой панели «Сохранить перед закрытием?».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseAnswer {
    /// «Да (Y)» — сохранить и закрыть.
    Save,
    /// «Нет (N)» — закрыть без сохранения.
    Discard,
    /// «Отмена (C)» / Esc — оставить холст открытым.
    Cancel,
}

struct PaintApp {
    doc: Document,
    file: Option<PathBuf>,
    open_path: String,
    /// Найденные в корневой папке программы имена текстур бумаги (`papertex`).
    paper_names: Option<Vec<String>>,
    /// Окно «Настройки холста» (бумага слоя: текстура, масштаб, поворот, режим).
    show_canvas_settings: bool,
    /// Миниатюры текстур бумаги для сетки окна «Настройки холста».
    paper_thumbs: HashMap<String, egui::TextureHandle>,
    /// Пресеты окна «Настройки холста» (папка `presets/canvas`) и выбранный пресет.
    paper_presets: canvas_presets::Store,
    paper_preset_sel: Option<String>,
    paper_preset_ask_new: Option<String>,
    paper_preset_rename: Option<(String, String)>,
    /// Имена форм (`blotmap`) и текстур кисти (`brushtex`) из папки SAI.
    grain_names: Option<GrainNames>,
    /// Слепок папок `tips` и время последней проверки: новые картинки видны без перезапуска.
    tip_stamp: Option<u64>,
    tip_scan_at: Option<Instant>,
    /// Миниатюры сетки отпечатков в окне параметров кисти (ключ — имя отпечатка, `""` — круг).
    tip_grid_tex: std::collections::HashMap<String, egui::TextureHandle>,
    /// Кисти из мастерской (`brushes/dev/`): когда смотрели и время отметки `.changed`.
    dev_checked: Instant,
    dev_stamp: Option<std::time::SystemTime>,
    /// Плагины: установленные, ошибки загрузки, отметка `plugins/dev/.changed`.
    plugins: Vec<plugins::Installed>,
    plugin_errors: Vec<String>,
    plugins_stamp: Option<std::time::SystemTime>,
    /// Окно параметров команды: плагин, команда, значения.
    plugin_ask: Option<PluginAsk>,
    /// Окно установки: проверенный пакет и путь к нему.
    plugin_install: Option<(paint_plugin::Plugin, PathBuf)>,
    show_plugins: bool,
    /// Журнал последних запусков (для окна «Плагины»).
    plugin_log: Vec<String>,
    /// Ошибка своей динамики из плагина у текущего мазка (показывается после него).
    dyn_error: Option<paint_plugin::DynError>,
    /// Водяной знак: настройки, добавлять ли при экспорте картинки, открыто ли окно, предпросмотр.
    watermark: paint_formats::watermark::Watermark,
    watermark_on: bool,
    show_watermark: bool,
    watermark_preview: Option<egui::TextureHandle>,
    /// Запись процесса рисования (у активного холста), окно выгрузки и идущая выгрузка.
    rec: Option<paint_formats::record::Recorder>,
    rec_export: Option<recording::ExportDialog>,
    rec_job: Option<recording::Job>,
    /// Правка выбранного слоя 3D и видно ли окно «3D».
    s3d: Option<scene3d::Edit3d>,
    show_3d: bool,
    /// Окно «Стиль и коррекция слоя».
    show_style: bool,
    /// Окно «Автодействия» и его наборы.
    show_actions: bool,
    actions: actions::ActionsUi,
    /// Поиск команд, быстрый доступ, рабочие пространства.
    custom: customize::CustomUi,
    /// Окно «Таймлайн» и проигрывание.
    timeline: timeline::TimelineUi,
    /// Дерево вкладок стыкуемых панелей и его последний сохранённый текст.
    dock: egui_dock::DockState<dock::Tab>,
    dock_saved: String,
    /// Места плавающих окон стыковки: (номер поверхности, x, y, ширина, высота).
    dock_windows: Vec<(usize, [f32; 4])>,
    /// Стыкуемые панели рисуются, а дерево вкладок вынуто: сохранение настроек — отложить.
    panels_busy: std::cell::Cell<bool>,
    save_later: std::cell::Cell<bool>,
    /// Окно «Марионетка» и булавки на холсте.
    puppet: puppet_ui::PuppetUi,
    s3d_mode: scene3d::MouseMode,
    /// Перетаскивание слоя в списке: какой слой и строки списка (путь, прямоугольник, папка ли).
    layer_drag: Option<LayerDrag>,
    /// Перетаскивание полоски режим/непрозрачность в строке слоя. Значение
    /// показывается как preview и попадает в документ только на отпускании.
    layer_prop_drag: Option<layer_row_ui::OpacityDrag>,
    /// Линейка (прямая или эллипс) и её правка Ctrl + перетаскиванием: что взяли и где было.
    ruler: ruler::Ruler,
    ruler_drag: Option<(ruler::Grip, [f32; 2])>,
    /// Кисть рисует в маске выбранного слоя, а не в слое.
    mask_edit: bool,
    /// Мазок в маске: штрих (его покрытие), маска до мазка, к какому значению ведёт мазок.
    mask_stroke: Option<(Stroke, paint_core::layer::LayerMask, u16)>,
    /// Виды панели цвета: круг, ползунки RGB, ползунки HSV.
    color_views: [bool; 6],
    /// Черновик панели цвета (Scratch Pad в SAI).
    scratch: ScratchPad,
    /// Свой обозреватель файлов (FileViewer в SAI): открытое окно, «всегда использовать»,
    /// закладки и последняя папка.
    viewer: Option<file_viewer::FileViewer>,
    always_viewer: bool,
    viewer_marks: Vec<PathBuf>,
    viewer_dir: Option<PathBuf>,
    viewer_view: (u8, u8),
    /// «Настройки»: действующие и окно правки (копия до OK).
    opts: Options,
    opts_edit: Option<Options>,
    /// Удерживаемая клавиша: какая, когда нажата, что вернуть.
    spring: Option<(egui::Key, Instant, SpringUndo)>,
    /// Инструмент до последнего переключения клавишей (для повторного нажатия).
    prev_tool: (Tool, usize),
    /// Когда было последнее сочетание с Ctrl или Alt (защита от случайного сдвига слоя).
    last_mod_key: Option<Instant>,
    /// Смеситель цвета: четыре строки — два края и метка взятого цвета.
    mixer: [[Color32; 2]; 4],
    mixer_pos: [Option<f32>; 4],
    /// Образцы цвета и выбранная ячейка.
    swatches: Vec<Option<Color32>>,
    /// Наборы образцов (SAI 2020+): имя и цвета; текущий набор — в `swatches`.
    swatch_sets: Vec<(String, Vec<Option<Color32>>)>,
    swatch_set: usize,
    /// Окно «Менеджер ресурсов».
    assets: Option<AssetsWindow>,
    /// Группы ресурсов: «вид/имя» → группа.
    asset_groups: std::collections::BTreeMap<String, String>,
    /// Недавние цвета мазков, новые первыми.
    recent_colors: Vec<Color32>,
    swatch_sel: usize,
    layer_rects: Vec<(Vec<usize>, Rect, bool)>,
    /// Выбранные строки списка слоёв (текущий слой — `selected`, остальные — для групповых
    /// операций и подсветки). Shift задаёт диапазон, Ctrl/⌘ переключает одну строку.
    layer_sel: Vec<Vec<usize>>,
    /// Начало диапазона для Shift; ставится обычным или Ctrl-щелчком.
    layer_anchor: Option<Vec<usize>>,
    /// Порядок строк прошлого кадра (с учётом раскрытых папок) — для Shift-диапазона.
    layer_order_last: Vec<Vec<usize>>,
    status: String,
    notes: Vec<String>,
    /// Когда размер кисти или «Пластики» последний раз правили из панели: пока указатель
    /// на полосе размера, в центре холста показывается кружок настоящего размера.
    size_preview: Option<Instant>,
    /// Размер прошлого кадра — ловим любое изменение размера (полоса, клавиши, меню),
    /// чтобы кружок в центре холста не зависел от того, какой именно Response его вернул.
    size_seen: f32,
    size_seen_brush: usize,
    zoom: f32,
    /// Точка холста, которая показана в левом верхнем углу области просмотра.
    offset: Vec2,
    fit_pending: bool,
    /// Только что открыт документ: первый показ рисуем целиком за один кадр, без
    /// «проявляющихся» полосами плиток.
    open_burst: bool,
    tool: Tool,
    brushes: Vec<BrushTool>,
    /// Группы инструментов (вкладки над сеткой) и открытая вкладка.
    tool_groups: Vec<String>,
    tool_group: usize,
    /// Переименование группы: номер и новое имя.
    group_rename: Option<(usize, String)>,
    /// Инструмент при прошлом показе вкладок: выбран другой (клавишей) — открыть его группу.
    tab_brush: usize,
    /// Диапазон полоски размера кисти (номер в `SIZE_RANGES`).
    size_range: u8,
    /// Миниатюра навигатора: уменьшенная копия холста (с усреднением, как в SAI — тонкие линии
    /// не рвутся), её масштаб и размер; плитки ядра, изменённые с прошлого показа.
    nav: Option<(f32, [usize; 2], Vec<Color32>, egui::TextureHandle)>,
    nav_dirty: HashSet<Key>,
    /// Когда смотрели занятость диска и что увидели.
    disk_seen: Option<(Instant, Option<(u64, u64)>)>,
    /// Библиотека кистей, её окно и образцы мазков для карточек.
    lib: Option<library::Library>,
    lib_win: LibWindow,
    lib_tex: HashMap<String, egui::TextureHandle>,
    /// Пресеты инструментов: свои (папка `presets`) и встроенные; окно и его состояние.
    presets: presets::Store,
    presets_ui: PresetsUi,
    /// Плавающее окно «Параметры кисти» открыто (кнопка рядом с вкладками пресетов).
    params_open: bool,
    /// Высота плавающего окна «Параметры кисти»: None — по краю экрана, Some — тянули снизу.
    bp_h: Option<f32>,
    bp_cur: f32,
    /// Высота содержимого окна «Параметры кисти» с прошлого кадра (окно жмётся по ней).
    bp_content_h: f32,
    /// Категория, для которой измерена `bp_content_h`.
    bp_content_tab: u8,
    /// Выбранная категория в окне «Параметры кисти»: 0 — базовые, 1 — управление формой,
    /// 2 — россыпь, 3 — цвет, 4 — зерно, 5 — текстура, 6 — влажный край, 7 — смешивание.
    bp_tab: u8,
    brush: usize,
    /// Основной цвет в HSV (тон хранится и у серых), фоновый — RGB.
    hsv: [f32; 3],
    back: Color32,
    stabilizer: paint_core::stabilizer::Level,
    selected: Vec<usize>,
    live: Option<LiveStroke>,
    smoother: Stabilizer,
    display: DisplayMap,
    /// Уровень детализации показа: экранная плитка DT×DT покрывает `DT << disp_level` точек
    /// холста (при уменьшении меньше 50 % — уменьшенная копия, а не весь холст в полную величину).
    disp_level: u32,
    /// Полноразмерные сведённые плитки для смены LOD без пересчёта.
    full_tiles: FullTileCache,
    /// Курсор фоновой догрузки всего холста в `full_tiles`: после открытия/правки
    /// невидимые плитки досчитываются в простое, чтобы уменьшение масштаба не показывало
    /// пустые места за пределами прежнего окна.
    prefetch_pos: usize,
    prefetch_more: bool,
    /// До какого момента идёт непрерывное масштабирование/панорама: фоновая сборка
    /// пирамиды и предзагрузка текстур не должны отнимать бюджет кадра у UI.
    view_busy_until: Option<Instant>,
    /// Прошлый показанный масштаб (для отметки активного изменения вида).
    last_shown: f32,
    /// Режим фильтрации текстур: 0 — LINEAR, 1 — LINEAR+MIPMAP, 2 — NEAREST (≥200 %),
    /// 3 — NEAREST (точные 100 %). С гистерезисом, чтобы колесо у границ не пересоздавало
    /// все текстуры плиток каждый кадр.
    tex_mode: u8,
    tex_options: egui::TextureOptions,
    /// Пирамида экранных плиток по уровням LOD (кроме активного уровня в `display`):
    /// строится фоном из `full_tiles`, чтобы смена масштаба была мгновенной.
    level_maps: HashMap<u32, DisplayMap>,
    pyramid_plan: Vec<u32>,
    pyramid_slot: usize,
    pyramid_pos: usize,
    pyramid_initialized: bool,
    /// Уровень подложки прежнего масштаба (карта хранится в `level_maps`).
    disp_fallback: Option<u32>,
    /// Экранные плитки, выброшенные ради памяти (далеко от вида): пересчитать, когда станут видны.
    disp_evicted: HashSet<(i32, i32)>,
    /// Заголовок окна, отправленный системе последним.
    last_title: String,
    queue: VecDeque<Key>,
    queued: HashSet<Key>,
    gpu_race: gpu_composite::Race,
    /// Идёт мазок, и показ экранных плиток считает видеокарта (без CPU-сведения и чтения назад).
    gpu_live_active: bool,
    /// Мазок закончен: этот кадр ещё рисуем на видеокарте (с финальными плитками).
    gpu_live_end_frame: bool,
    /// После мазка экранные плитки остаются за видеокартой: CPU-тень не догоняется,
    /// пока GPU-плитки действительны (до внешней правки/смены вида/слоя).
    gpu_live_hold: bool,
    /// Ключи холста, чьи CPU-пиксели экранных плиток устарели, пока показ ведёт GPU.
    gpu_live_stale: HashSet<Key>,
    /// Все плитки текущего видеопамятного предпросмотра (включая уже показанные в прошлых
    /// кадрах): в цепочке коррекций соседние плитки тоже должны читать свежий предпросмотр.
    gpu_live_preview_keys: HashSet<Key>,
    /// Изменённые плитки активного слоя за кадр: uid слоя → ключи.
    gpu_live_layer_keys: HashMap<u64, HashSet<Key>>,
    /// Экранные плитки, которые нужно обновить на видеокарте: dk → плитки холста.
    gpu_live_dirty: HashMap<(i32, i32), HashSet<Key>>,
    /// Фоновая предзагрузка плиток слоёв в атлас (пока перо не рисует).
    gpu_prewarm_keys: Vec<Key>,
    gpu_prewarm_pos: usize,
    gpu_prewarm_level: u32,
    gpu_prewarm_displen: usize,
    pen: pen::PenFeed,
    /// Ручка окна (Windows): по ней берётся свежее положение системного курсора для кружка кисти.
    hwnd: isize,
    /// Прошлое показанное положение кружка: по нему видно, убежал ли системный курсор вперёд
    /// событий окна или это просто мышь, стоящая в стороне.
    cursor_shown: Option<Pos2>,
    /// Куда перо (нативный источник/WinTab) показывало в прошлом кадре. Если в этом кадре оно
    /// не сдвинулось, а системный курсор ушёл — источник пера молчит, берём курсор.
    pen_base: Option<Pos2>,
    /// Куда перо показывает в этом кадре (до подмены системным курсором).
    pen_cand: Option<Pos2>,
    /// Где и что рисовать кружком кисти в конце кадра (см. `CursorEnd`).
    cursor_end: Option<CursorEnd>,
    /// Замер кадров наведении (`PAINT_HOVER`): интервалы между кадрами с кружком.
    hover_log: bool,
    hover_last: Option<Instant>,
    hover_ms: Vec<f32>,
    /// Прошлое положение кружка: пока оно меняется, кадры просим сами (`PAINT_HOVER_PUMP=0`
    /// выключает) — иначе окно ждёт событий мыши, а они у пера приходят реже экрана.
    hover_pos: Option<Pos2>,
    hover_pump: bool,
    /// id последнего пера/касания из Windows Ink; по нему `GetPointerInfo` даёт свежую
    /// нативную позицию без мышиной совместимости.
    last_touch_id: Option<u64>,
    /// Сила последнего касания пера (Windows Ink); `None` — в этом сеансе пера ещё не было.
    touch_force: Option<f32>,
    touch_down: bool,
    /// Текущий мазок начат пером (касанием): до его конца нажим берётся от пера, даже когда
    /// касание уже кончилось — иначе последняя точка при отрыве шла бы с нажимом мыши 1,0.
    stroke_by_touch: bool,
    /// Последний использованный нажим — для строки состояния.
    last_pressure: f32,
    last_source: &'static str,
    /// Область холста на экране в прошлом кадре — для навигатора.
    view: Rect,
    show_open: bool,
    /// Окно «Открыть» с недавними миниатюрами (弹窗 выбора из最近).
    picker_open: bool,
    show_new: bool,
    /// Окно нового холста открыто само при запуске: закрыть его без холста нельзя.
    startup_new: bool,
    /// Бумага, выбранная для нового холста (пусто — без текстуры).
    new_paper: String,
    /// 0…1 — идёт поворот листа в окне нового холста; 1 — покой.
    new_rot: f32,
    /// Углы листа до и после текущего поворота (0° или 90°).
    new_rot_start: f32,
    new_rot_target: f32,
    /// Все заготовки показаны повёрнутыми на 90° (как в C3).
    new_rotated: bool,
    /// Размер до поворота: по нему показываются цифры, пока лист крутится.
    new_rot_from: [u32; 2],
    /// Верхнее меню «…» и панель «添加尺寸».
    new_opts_open: bool,
    new_size_open: bool,
    /// Имя новой заготовки в панели «添加尺寸».
    new_preset_name: String,
    new_size: [u32; 2],
    /// Заготовки размеров холста (SAI 2018+): имя, ширина, высота; выбранная — по номеру.
    canvas_presets: Vec<(String, u32, u32)>,
    preset_sel: Option<usize>,
    show_about: bool,
    /// Системная строка меню уже поставлена (macOS).
    mac_menu_ready: bool,
    /// Есть несохранённые изменения.
    dirty: bool,
    /// В открытом файле были слои контура или фигур (их кривые при сохранении станут растром).
    had_vectors: bool,
    show_save_as: bool,
    /// Выход: окно вопроса, сохранение по очереди (какой холст ждём), выход разрешён.
    exit_ask: bool,
    exit_saving: bool,
    exit_waiting: Option<usize>,
    exit_ok: bool,
    /// Выход запрошен из меню/системного Quit: красная кнопка macOS не должна
    /// возвращать на стартовую страницу вместо настоящего выхода.
    quit_requested: bool,
    /// Инструмент «Текст»: шрифт и размер по умолчанию, открытая правка, строка поиска шрифта.
    text_font: String,
    text_size: f32,
    /// «Прямая линия» на быстрой панели: каждый штрих — прямая (как в SAI).
    straight: bool,
    /// Идёт «Закрыть все виды».
    closing_all: bool,
    /// «Прозрачный цвет» (клетка у квадратов цвета): кисть стирает. Выбор цвета его снимает.
    transparent: bool,
    prev_hsv: [f32; 3],
    /// «Показать только этот слой»: видимость слоёв до него.
    solo: Option<Vec<(Vec<usize>, bool)>>,
    /// Режим выделения с панели (Shift/Alt его перебивают) и пипетка только по текущему слою.
    sel_mode: Combine,
    pick_layer: bool,
    /// Инструмент «Поворот вида»: прошлая точка перетаскивания.
    rot_last: Option<Pos2>,
    /// Удержанный Esc: навигация вида и короткие тапы.
    esc_state: EscState,
    /// Прямой штрих: откуда и ластиком ли; последняя точка штриха и конец прошлого (Shift +
    /// нажатие ведёт прямую от него).
    line_from: Option<(InputPoint, bool)>,
    last_point: Option<InputPoint>,
    last_end: Option<InputPoint>,
    text_bold: bool,
    text_italic: bool,
    text_vertical: bool,
    /// Прокрутить список шрифтов к выбранному (при показе панели текста).
    font_scroll: bool,
    text_edit: Option<TextEditing>,
    font_filter: String,
    /// Системное окно «Открыть» / «Сохранить», ждущее ответа.
    file_dialog: Option<files::Pending>,
    /// Для окон, которые открываются не из кадра (клавиши, «Сохранить»).
    ctx: Option<egui::Context>,
    save_path: String,
    /// Миниатюры слоёв по пути в дереве; сбрасываются после правок.
    thumbs: HashMap<Vec<usize>, egui::TextureHandle>,
    /// Виртуальное перо для проверок без планшета (`PAINT_VIRTUAL_PEN`).
    virtual_pen: Option<virtual_pen::VirtualPen>,
    /// Кадров после конца сценария до сохранения результата (`PAINT_VIRTUAL_PEN_OUT`).
    virtual_done: u32,
    /// Сколько точек сценария уже проиграно, и был ли промежуточный снимок (`PAINT_VIRTUAL_PEN_MIDSHOT`).
    virtual_moves: u32,
    virtual_mid: bool,
    /// Одноразовая сверка шейдера влажного края с процессором (`PAINT_WET_CHECK`).
    wet_checked: bool,
    /// Сводка по нажиму от пера за сеанс: (источник, мин., макс., число замеров) — для проверок.
    pen_stats: HashMap<&'static str, (f32, f32, u32)>,
    started: Instant,
    /// Для `PAINT_TIMING`: когда начали показ холста целиком (после открытия или нового холста).
    timing: Option<Instant>,
    /// Плитки холста, видимые в окне (лево, верх, право, низ включительно), — по прошлому кадру.
    view_tiles: Option<[i32; 4]>,
    /// Для какой пары (вид, уровень) очередь видимого уже пополняли, и надо ли ещё раз.
    filled_view: Option<([i32; 4], u32)>,
    refill_view: bool,
    /// Инерция панорамы после отпускания пробела/средней кнопки/тачпада.
    pan_flick: PanFlick,
    /// До этого времени колесо не масштабирует: ещё идёт панорама тачпада.
    wheel_pan_until: f64,
    /// Пересчёт всего холста идёт: на экране прежняя картинка, пока видимые плитки не готовы,
    /// и потом сразу вся новая — без «волн» (с какого времени держим).
    hold: Option<Instant>,
    /// Отложенный полный пересчёт (смена параметров коррекции, свойств слоёв): копится за
    /// кадр и выполняется один раз перед `render_pending`, а не в каждом обработчике UI.
    pending_refresh_all: bool,
    /// Слои, свойства которых изменились в этом кадре: пересчитать только их плитки.
    pending_layer_refresh: Vec<Vec<usize>>,
    /// Параметры коррекции менялись: нужен снимок параметров на проход показа, чтобы кадр
    /// не смешивал старые и новые значения по плиткам.
    pending_adjust_refresh: bool,
    /// Снимок параметров коррекций для текущего прохода (None — считать по документу).
    render_adjusts: Option<std::sync::Arc<HashMap<u64, paint_core::adjust::Adjust>>>,
    /// Номер правки параметров коррекции и номер, с которым начат текущий проход.
    adjust_version: u64,
    pass_adjust_version: u64,
    sel_drag: Option<SelDrag>,
    /// Многоугольное лассо: вершины, пока многоугольник не закрыт (Enter, двойной щелчок).
    sel_poly: Option<SelDrag>,
    /// Лассо: многоугольником и со сглаженным краем (настройки инструмента, как в SAI).
    lasso_polygon: bool,
    lasso_aa: bool,
    grow_dialog: Option<GrowDialog>,
    outline_dialog: Option<OutlineDialog>,
    /// Последние ширина и положение обводки (окно открывается с ними, как в SAI).
    outline_last: (u32, u8, bool),
    /// Прошлые «Расширить/Сузить выделение» (px) и окно холста (пропорции, пересчёт, привязка).
    grow_last: u32,
    canvas_last: (bool, paint_core::resample::Mode, (u8, u8)),
    gradient: Option<GradientEdit>,
    grad_opts: GradientOpts,
    transform_kind: TransformKind,
    /// Плавающий вид, если открыт.
    float_view: Option<FloatView>,
    /// Какой вид сейчас рисуется (0 — главный, 1 — плавающий) и какой принимает ввод.
    drawing_view: u8,
    input_view: u8,
    /// Вкладки холстов: на месте активной — `None` (её поля — в самом `PaintApp`).
    tabs: Vec<Option<Tab>>,
    active_tab: usize,
    /// Счётчик давности кэшей вкладок для LRU-вытеснения.
    cache_clock: u64,
    /// Вкладки внизу (виды холстов) и активная; у каждого холста хотя бы один вид.
    views: Vec<TabView>,
    active_view: usize,
    /// Закрыть вкладку с несохранёнными изменениями — спросить.
    close_ask: Option<usize>,
    /// Клавиша большой панели закрытия (Y / N / C / Esc), снятая до обработки сочетаний.
    close_key: Option<CloseAnswer>,
    /// Вкладка, которую закрыть сразу после успешного сохранения («Да» в панели закрытия).
    close_save: Option<usize>,
    /// Настройки меню «Окно».
    win: WindowOpts,
    /// Нажата Tab (`Some(shift)`), перехвачена до egui в `raw_input_hook`.
    tab_pressed: Option<bool>,
    /// Окно «Цвет фона холста»: выбираемый цвет.
    bg_color_edit: Option<[u8; 3]>,
    /// Недавние файлы, сверху — последний.
    recent: Vec<PathBuf>,
    /// Полоса недавних работ на стартовом экране (миниатюры и страницы).
    recent_works: new_canvas::RecentWorks,
    /// Системный буфер обмена и клавиша «Вставить».
    clip: clip::Clip,
    /// Где лежало последнее скопированное у нас (x, y, ширина, высота) — вставка на то же место.
    clip_own: Option<(i32, i32, u32, u32)>,
    /// Окно «Свойства слоя»: слой и новое имя.
    layer_props: Option<(Vec<usize>, String)>,
    /// Окно «Свойства» инструмента сетки: номер, имя, вторая строка.
    tool_props: Option<(usize, String, String, Option<keys::Binding>)>,
    /// Окно «Свойства» инструмента ждёт клавишу.
    tool_key_capture: bool,
    /// Поиск в окне «Клавиши».
    keys_filter: String,
    /// Ползунок «Перспектива» трансформации, 0–100.
    transform_perspective: u8,
    /// Деление сетки деформации (столбцы, строки) и «Смешивание» складок.
    grid_div: [u8; 2],
    grid_blend: bool,
    /// Спросить перед переводом в оттенки серого.
    ask_gray: bool,
    /// Нажим ниже «минимального нажима для мазка» (по последнему `pressure`).
    below_min: bool,
    /// Перо коснулось слабее порога: мазок начнётся, когда нажим его превысит (ластик ли).
    pending_start: Option<bool>,
    /// Shift после начала мазка: точка, от которой мазок идёт прямо, и ось (`true` — по
    /// горизонтали), когда она выбрана.
    shift_lock: Option<(InputPoint, Option<bool>)>,
    /// «Срезать крючки»: придержанные точки мазка.
    hook: Option<HookBuf>,
    /// Образец мазка текущей кисти: ключ (настройки текстом) и картинка.
    brush_preview: Option<(String, egui::TextureHandle)>,
    move_drag: Option<MoveDrag>,
    transform: Option<Transform>,
    /// Мазок пера или ластика выделения и его путь на холсте (для показа во время мазка).
    sel_stroke: Option<(Stroke, Vec<Vec2>)>,
    /// Мазок пера на слое контура: точки с нажимом (станут кривой при отрыве пера).
    line_stroke: Option<Vec<paint_core::vectorize::StrokePoint>>,
    line_tool: LineTool,
    line_edit: Option<LineEdit>,
    /// Вид фигуры и фигура, которую сейчас тянут (углы рамки на холсте).
    shape_kind: paint_formats::linework::ShapeKind,
    shape_drag: Option<(Vec2, Vec2)>,
    shape_tool: ShapeTool,
    /// Захваченный узел фигуры и рабочая копия кривых.
    shape_node: Option<((usize, usize, usize), Vec<paint_formats::sai2_vector::Shape>)>,
    shape_moved: bool,
    /// Точки «Линии» и «Кривой» по щелчкам и слой, на котором их ставят.
    line_plot: Option<(Vec<usize>, Vec<[f64; 2]>)>,
    /// Какой кисти уже применён её `line_tool`.
    line_tool_brush: usize,
    /// Диалог «Изменить разрешение» / «Изменить размер»: новые размеры, сохранять пропорции,
    /// способ пересэмплирования, привязка.
    canvas_dialog: Option<CanvasDialog>,
    filter: Option<FilterDialog>,
    /// Настройки последнего закрытого фильтра (без пикселей) — следующее окно открывается с ними.
    filter_last: Option<FilterDialog>,
    frame_stats: Option<std::rc::Rc<std::cell::RefCell<FrameStats>>>,
    /// Точки штриха, ещё не нарисованные (см. `drain_points`).
    pending_points: VecDeque<InputPoint>,
    /// Прошлая точка пера на экране и её нажим (для `resample_moves`).
    raw_last: Option<(Pos2, f32)>,
    /// Область списка слоёв — от неё считаются id «папка открыта» (для клавиши Alt+\).
    layers_ui: Option<egui::Id>,
    /// Пикселей экрана на точку интерфейса (масштаб Windows, «Масштаб интерфейса»): «100 %» вида
    /// — пиксель холста на пиксель экрана, как в SAI.
    ppp: f32,
    cp_sel: Option<CpSelection>,
    /// Разобранные кривые текущего слоя контура для показа узлов: слой, отпечаток, кривые.
    line_view: Option<(Vec<usize>, u64, Vec<paint_formats::sai2_vector::Shape>)>,
    /// Фоновый предпросмотр фильтра; номер последних настроек и номер показанного на слое.
    filter_job: Option<FilterJob>,
    filter_gen: u64,
    filter_shown: Option<u64>,
    /// Свои клавиши, окно «Клавиши» и действие, которому сейчас назначают клавишу.
    keymap: keys::Keymap,
    show_keys: bool,
    key_capture: Option<keys::Action>,
    /// Восстановление после сбоя: когда последний раз писали копию; копия пишется сейчас;
    /// найденные копии прошлых запусков (файл, исходный путь, размер, метка запуска).
    recovery_at: Instant,
    recovery_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Поток, пишущий копию для восстановления (при выходе — дождаться его).
    recovery_job: Option<std::thread::JoinHandle<()>>,
    recovery_dirty: bool,
    /// Метка текущего запуска: при нормальном выходе удаляем только свои копии.
    recovery_session: String,
    /// Все копии для восстановления — нижняя полоса стартовой страницы.
    recovery: Vec<new_canvas::RecoveryEntry>,
    recovery_strip: new_canvas::RecoveryStrip,
    /// Домашняя страница с календарём (перенос календаря Photocraft).
    home_calendar: home_calendar::HomeCalendar,
    /// Поворот вида (радианы) и зеркало вида по горизонтали — только показ, рисунок не меняется.
    view_angle: f32,
    view_flip: bool,
    /// Граница выделения для показа; пересчитывается после правок выделения.
    sel_outline: Vec<[(i32, i32); 2]>,
    sel_dirty: bool,
    show_selection: bool,
    /// Допуск волшебной палочки, 0..=255.
    wand_tolerance: u8,
    /// Протяжка по холсту, правящая допуск палочки или заливки (влево — меньше, вправо — больше).
    tol_drag: Option<TolDrag>,
    /// Палочка и заливка: закрывать щели контура до 2·N px; расширять под линию на N px.
    fill_gap: u32,
    /// «Уменьшить мелкие пропуски» у палочки и заливки (SAI 2 2026).
    fill_omissions: bool,
    fill_expand: u32,
    /// Настройки заливки лассо.
    lassofill: lassofill::Settings,
    /// Настройки «Обводки и заливки» (Enclose & Fill).
    enclosefill: enclosefill::Settings,
    /// Пластика: куда действует (0 — текущий слой, 1 — группа, 2 — все слои).
    liquify_target: u8,
    /// Режим пластики: 0 — перемещение, 1 — расширение, 2 — сжатие.
    liquify_mode: u8,
    /// Сессия пластики: содержимое слоёв уже в видеопамяти.
    liquify_session: Option<gpu_liquify::Session>,
    /// Точка прошлого шага мазка пластики.
    liquify_last: Option<Vec2>,
    /// Настройки листовой кисти (заливка внутри обводки).
    willow_aa: bool,
    /// Замкнутый контур: чётность пересечений, как interlace в C3.
    willow_closed: bool,
    willow_opacity: u8,
    /// Разброс цвета одной заливки, % (0 — цвет переднего плана без изменений).
    willow_jitter: u8,
    /// Цвет текущего штриха после разброса; один на штрих, чтобы превью и запись совпали.
    willow_stroke_color: Option<Color32>,
    /// Сессия листка: пиксели слоя уже в видеопамяти.
    willow_session: Option<gpu_willow::Session>,
    /// Точка прошлого шага обводки.
    willow_last: Option<Vec2>,
    /// Сколько пути накопилось после последней выпущенной точки (доля шага 4 px).
    willow_accum: f32,
    /// Точки обводки текущего листка.
    willow_points: Vec<Vec2>,
    /// Проверочный запуск: инструмент уже выбран из `PAINT_TEST_KIND`.
    test_tool_done: bool,
    /// Обновление с GitHub: состояние фоновой проверки и загрузки.
    update: update::Shared,
    show_update: bool,
    check_updates: bool,
    /// Тёмная тема интерфейса.
    dark_theme: bool,
    /// Окно истории открыто.
    show_history: bool,
    /// Пиксельная сетка при увеличении от 800 %.
    pixel_grid: bool,
    /// Бесшовный режим: холст показан плиткой 3×3, мазки переходят через края.
    wrap_around: bool,
    /// Опорные картинки поверх холста.
    refs: Vec<RefImage>,
    next_ref: u64,
    /// Где открыта палитра по правому щелчку (точка экрана) и в каком кадре.
    popup_at: Option<Pos2>,
    popup_frame: u64,
    /// Симметрия: 0 — нет, 1 — ось по вертикали (лево ↔ право), 2 — по горизонтали, 3 — обе.
    symmetry: u8,
    /// Симметрия по кругу (`symmetry == 4`): частей 1–20, с отражением, угол первой оси (°),
    /// центр (`None` — середина холста).
    sym_n: u8,
    sym_mirror: bool,
    sym_angle: f32,
    sym_center: Option<[f32; 2]>,
}

impl PaintApp {
    fn new(path: Option<PathBuf>, pen: pen::PenFeed) -> Self {
        let mut brushes = brush_tools();
        let mut groups = tool_groups();
        add_sai2_groups(&mut brushes, &mut groups);
        // Запуск без файла — сразу выбор холста, как в SAI. Переменные для снимков,
        // самопроверки и виртуального пера оставляют прежний холст по умолчанию.
        let startup_new = path.is_none()
            && std::env::var_os("PAINT_CANVAS").is_none()
            && std::env::var_os("PAINT_SHOW_DIALOG").is_none()
            && std::env::var_os("PAINT_VIRTUAL_PEN").is_none()
            && std::env::var_os("PAINT_TEST_KIND").is_none();
        let mut app = Self {
            doc: if startup_new { new_document(1, 1) } else { new_document(4960, 3508) },
            file: None,
            open_path: path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            paper_names: None,
            show_canvas_settings: false,
            paper_thumbs: HashMap::new(),
            paper_presets: canvas_presets::Store::open(),
            paper_preset_sel: None,
            paper_preset_ask_new: None,
            paper_preset_rename: None,
            grain_names: None,
            tip_stamp: None,
            tip_scan_at: None,
            tip_grid_tex: Default::default(),
            dev_checked: Instant::now(),
            dev_stamp: None,
            plugins: Vec::new(),
            plugin_errors: Vec::new(),
            plugins_stamp: None,
            plugin_ask: None,
            plugin_install: None,
            show_plugins: false,
            plugin_log: Vec::new(),
            dyn_error: None,
            watermark: Default::default(),
            watermark_on: false,
            show_watermark: false,
            watermark_preview: None,
            rec: None,
            rec_export: None,
            rec_job: None,
            s3d: None,
            show_3d: false,
            show_style: false,
            show_actions: false,
            actions: Default::default(),
            custom: Default::default(),
            timeline: Default::default(),
            dock: dock::default_layout(false, false),
            dock_saved: String::new(),
            dock_windows: Vec::new(),
            panels_busy: Default::default(),
            save_later: Default::default(),
            puppet: Default::default(),
            s3d_mode: scene3d::MouseMode::Camera,
            layer_drag: None,
            layer_prop_drag: None,
            ruler: ruler::Ruler::default(),
            ruler_drag: None,
            color_views: [true, false, true, false, false, false],
            scratch: ScratchPad::new(1.0),
            viewer: None,
            always_viewer: false,
            viewer_marks: Vec::new(),
            viewer_dir: None,
            viewer_view: (0, 0),
            opts: Options::default(),
            opts_edit: None,
            spring: None,
            prev_tool: (Tool::Brush, 0),
            last_mod_key: None,
            mixer: [[Color32::WHITE; 2]; 4],
            mixer_pos: [None; 4],
            swatches: vec![None; SWATCHES],
            swatch_sets: vec![(String::from(tr("Образцы")), vec![None; SWATCHES])],
            swatch_set: 0,
            assets: None,
            asset_groups: Default::default(),
            recent_colors: Vec::new(),
            swatch_sel: 0,
            mask_edit: false,
            mask_stroke: None,
            layer_rects: Vec::new(),
            status: String::new(),
            notes: Vec::new(),
            size_preview: None,
            size_seen: 0.0,
            size_seen_brush: usize::MAX,
            zoom: 1.0,
            offset: Vec2::ZERO,
            fit_pending: true,
            open_burst: true,
            tool: Tool::Brush,
            brushes,
            tool_groups: groups,
            tool_group: 0,
            group_rename: None,
            tab_brush: usize::MAX,
            size_range: 1,
            nav: None,
            nav_dirty: HashSet::new(),
            disk_seen: None,
            lib: library::Library::open(),
            lib_win: LibWindow::default(),
            lib_tex: HashMap::new(),
            presets: presets::Store::open(),
            presets_ui: PresetsUi::default(),
            params_open: false,
            bp_h: None,
            bp_cur: 320.0,
            bp_content_h: 0.0,
            bp_content_tab: 255,
            bp_tab: 0,
            // PAINT_BRUSH — номер кисти в сетке при запуске (для проверок виртуальным пером)
            brush: std::env::var("PAINT_BRUSH").ok().and_then(|v| v.parse().ok()).filter(|&i: &usize| i != 5 && i < 8).unwrap_or(0),
            hsv: [0.0, 0.0, 0.08],
            back: Color32::WHITE,
            stabilizer: paint_core::stabilizer::Level::Plain(3),
            selected: vec![0],
            layer_sel: vec![vec![0]],
            layer_anchor: Some(vec![0]),
            layer_order_last: Vec::new(),
            live: None,
            smoother: Stabilizer::new(3),
            display: HashMap::new(),
            disp_level: 0,
            full_tiles: FullTileCache::new(),
            prefetch_pos: 0,
            prefetch_more: false,
            view_busy_until: None,
            last_shown: 0.0,
            tex_mode: 0,
            tex_options: egui::TextureOptions::LINEAR,
            level_maps: HashMap::new(),
            pyramid_plan: Vec::new(),
            pyramid_slot: 0,
            pyramid_pos: 0,
            pyramid_initialized: false,
            disp_fallback: None,
            disp_evicted: HashSet::new(),
            last_title: String::new(),
            queue: VecDeque::new(),
            queued: HashSet::new(),
            gpu_race: Default::default(),
            gpu_live_active: false,
            gpu_live_end_frame: false,
            gpu_live_hold: false,
            gpu_live_stale: HashSet::new(),
            gpu_live_preview_keys: HashSet::new(),
            gpu_live_layer_keys: HashMap::new(),
            gpu_live_dirty: HashMap::new(),
            gpu_prewarm_keys: Vec::new(),
            gpu_prewarm_pos: 0,
            gpu_prewarm_level: u32::MAX,
            gpu_prewarm_displen: usize::MAX,
            pen,
            hwnd: 0,
            cursor_shown: None,
            pen_base: None,
            pen_cand: None,
            cursor_end: None,
            hover_log: std::env::var_os("PAINT_HOVER").is_some(),
            hover_last: None,
            hover_ms: Vec::new(),
            hover_pos: None,
            hover_pump: std::env::var("PAINT_HOVER_PUMP").map_or(true, |v| v != "0"),
            last_touch_id: None,
            touch_force: None,
            touch_down: false,
            stroke_by_touch: false,
            last_pressure: 1.0,
            last_source: tr("мышь"),
            view: Rect::NOTHING,
            show_open: false,
            picker_open: false,
            show_new: false,
            startup_new,
            new_paper: String::new(),
            new_rot: 1.0,
            new_rot_start: 0.0,
            new_rot_target: 0.0,
            new_rotated: false,
            new_rot_from: [2480, 3508],
            new_opts_open: false,
            new_size_open: false,
            new_preset_name: String::new(),
            new_size: [2480, 3508],
            canvas_presets: vec![
                ("A4".into(), 2480, 3508),
                ("A3".into(), 4961, 3508),
                ("1:1".into(), 3000, 3000),
                ("4K".into(), 3840, 2160),
            ],
            preset_sel: Some(0),
            show_about: false,
            mac_menu_ready: false,
            dirty: false,
            had_vectors: false,
            show_save_as: false,
            exit_ask: false,
            exit_saving: false,
            exit_waiting: None,
            exit_ok: false,
            quit_requested: false,
            text_font: String::new(),
            text_size: 20.0,
            straight: false,
            closing_all: false,
            transparent: false,
            prev_hsv: [0.0; 3],
            solo: None,
            sel_mode: Combine::Replace,
            pick_layer: false,
            rot_last: None,
            esc_state: EscState::default(),
            line_from: None,
            last_point: None,
            last_end: None,
            text_bold: false,
            text_italic: false,
            text_vertical: false,
            font_scroll: true,
            text_edit: None,
            font_filter: String::new(),
            file_dialog: None,
            ctx: None,
            save_path: String::new(),
            thumbs: HashMap::new(),
            virtual_pen: virtual_pen::VirtualPen::from_env(),
            virtual_done: 0,
            virtual_moves: 0,
            virtual_mid: false,
            wet_checked: false,
            pen_stats: HashMap::new(),
            started: Instant::now(),
            timing: None,
            view_tiles: None,
            filled_view: None,
            refill_view: false,
            pan_flick: PanFlick::default(),
            wheel_pan_until: 0.0,
            hold: None,
            pending_refresh_all: false,
            pending_layer_refresh: Vec::new(),
            pending_adjust_refresh: false,
            render_adjusts: None,
            adjust_version: 0,
            pass_adjust_version: 0,
            sel_drag: None,
            sel_poly: None,
            lasso_polygon: false,
            lasso_aa: true,
            grow_dialog: None,
            outline_dialog: None,
            outline_last: (1, 0, false),
            grow_last: 1,
            canvas_last: (true, paint_core::resample::Mode::Bicubic, (1, 1)),
            gradient: None,
            grad_opts: GradientOpts::default(),
            transform_kind: TransformKind::Free,
            tool_props: None,
            tool_key_capture: false,
            keys_filter: String::new(),
            clip: clip::Clip::new(),
            recent: Vec::new(),
            recent_works: new_canvas::RecentWorks::default(),
            bg_color_edit: None,
            win: WindowOpts::default(),
            tabs: vec![None],
            float_view: None,
            drawing_view: 0,
            input_view: 0,
            active_tab: 0,
            cache_clock: 0,
            views: vec![TabView { canvas: 0, view: FloatView { zoom: 1.0, offset: Vec2::ZERO, angle: 0.0, flip: false } }],
            active_view: 0,
            close_ask: None,
            close_key: None,
            close_save: None,
            tab_pressed: None,
            clip_own: None,
            layer_props: None,
            transform_perspective: 0,
            grid_div: [2, 2],
            grid_blend: false,
            below_min: false,
            ask_gray: false,
            pending_start: None,
            shift_lock: None,
            hook: None,
            brush_preview: None,
            move_drag: None,
            transform: None,
            sel_stroke: None,
            line_stroke: None,
            line_tool: LineTool::Pen,
            line_edit: None,
            shape_kind: paint_formats::linework::ShapeKind::Rectangle,
            shape_drag: None,
            shape_tool: ShapeTool::Template,
            shape_node: None,
            shape_moved: false,
            line_plot: None,
            line_tool_brush: usize::MAX,
            canvas_dialog: None,
            filter: None,
            filter_last: None,
            pending_points: VecDeque::new(),
            raw_last: None,
            layers_ui: None,
            ppp: 1.0,
            cp_sel: None,
            line_view: None,
            frame_stats: std::env::var_os("PAINT_FRAMES").map(|_| Default::default()),
            filter_job: None,
            filter_gen: 0,
            filter_shown: None,
            keymap: keys::defaults(),
            show_keys: false,
            key_capture: None,
            recovery_at: Instant::now(),
            recovery_busy: Default::default(),
            recovery_job: None,
            recovery_dirty: false,
            recovery_session: format!(
                "{:x}{:x}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
            ),
            recovery: Vec::new(),
            recovery_strip: new_canvas::RecoveryStrip::default(),
            home_calendar: home_calendar::HomeCalendar::default(),
            view_angle: 0.0,
            view_flip: false,
            sel_outline: Vec::new(),
            sel_dirty: false,
            show_selection: true,
            wand_tolerance: 10,
            tol_drag: None,
            fill_gap: 0,
            fill_omissions: false,
            fill_expand: 0,
            lassofill: Default::default(),
            enclosefill: Default::default(),
            liquify_target: 0,
            liquify_mode: 0,
            liquify_session: None,
            liquify_last: None,
            willow_aa: true,
            willow_closed: true,
            willow_opacity: 100,
            willow_jitter: 0,
            willow_stroke_color: None,
            willow_session: None,
            willow_last: None,
            willow_accum: 0.0,
            willow_points: Vec::new(),
            test_tool_done: false,
            update: std::sync::Arc::new(std::sync::Mutex::new(update::State::Idle)),
            show_update: false,
            check_updates: true,
            dark_theme: false,
            show_history: false,
            pixel_grid: false,
            wrap_around: false,
            refs: Vec::new(),
            next_ref: 0,
            popup_at: None,
            popup_frame: 0,
            symmetry: 0,
            sym_n: 6,
            sym_mirror: true,
            sym_angle: 0.0,
            sym_center: None,
        };
        app.load_settings();
        if app.startup_new {
            // Как в C3: новое окно открывается на A4, а не на последнем размере.
            if let Some((_, w, h)) = app.canvas_presets.first().cloned() {
                app.new_size = [w, h];
            }
            app.new_rot_from = app.new_size;
            app.new_rot = 1.0;
            app.new_rot_start = 0.0;
            app.new_rot_target = 0.0;
            app.new_rotated = false;
            app.preset_sel = Some(0);
        }
        app.recovery = recovery_entries();
        match path {
            Some(p) => app.open(p),
            None => app.invalidate_all(),
        }
        // Для проверок: PAINT_RULER=straight|ellipse — показать линейку при запуске.
        match std::env::var("PAINT_RULER").as_deref() {
            Ok("straight") => app.ruler.visible = true,
            Ok("ellipse") => {
                app.ruler.visible = true;
                app.ruler.kind = ruler::Kind::Ellipse;
            }
            _ => {}
        }
        // Для проверок вида на разных языках: PAINT_SHOW_DIALOG — открыть окно при запуске.
        match std::env::var("PAINT_SHOW_DIALOG").as_deref() {
            Ok("new") => app.show_new = true,
            Ok("open") => app.show_open = true,
            Ok("picker") => {
                app.picker_open = true;
                app.home_calendar.reset_for_picker();
            }
            Ok("save_as") => app.show_save_as = true,
            Ok("keys") => app.show_keys = true,
            Ok("about") => app.show_about = true,
            Ok("update") => app.show_update = true,
            Ok(d @ ("resolution" | "size")) => {
app.open_canvas_dialog(d == "resolution")
            }
            Ok("blur") => app.open_filter(FilterKind::GaussianBlur),
            Ok("bc") => app.open_filter(FilterKind::BrightnessContrast),
            Ok("lens") => app.open_filter(FilterKind::Lens),
            Ok("wave") => app.open_filter(FilterKind::Distort(paint_core::filters::DistortKind::Wave)),
            Ok("twirl") => app.open_filter(FilterKind::Distort(paint_core::filters::DistortKind::Twirl)),
            Ok("polar") => app.open_filter(FilterKind::Distort(paint_core::filters::DistortKind::Polar)),
            Ok("pencil") => app.open_filter(FilterKind::Pencil),
            Ok("artistic") => app.open_filter(FilterKind::Artistic),
            _ => {}
        }
        // Для проверок: PAINT_TOOL=move|marquee|lasso|wand — инструмент при запуске;
        // PAINT_SELECT=x0,y0,x1,y1 — готовое выделение прямоугольником.
        // для замеров: размер кисти (PAINT_BRUSH_SIZE) и новый холст ШxВ (PAINT_CANVAS)
        if let Some(v) = std::env::var("PAINT_BRUSH_SIZE").ok().and_then(|v| v.parse::<f32>().ok()) {
            let b = app.brush;
            app.brushes[b].params.size = v.clamp(0.1, 5000.0);
        }
        // Для проверок смешивающих/влажных кистей через виртуальное перо.
        if std::env::var("PAINT_BRUSH_MIX").as_deref() == Ok("1") {
            let b = app.brush;
            app.brushes[b].params.mix = Some(paint_core::mix::MixParams::new(0.5, 0.3, 0.2));
        }
        if std::env::var("PAINT_BRUSH_WET").as_deref() == Ok("1") {
            let b = app.brush;
            app.brushes[b].params.wet = Some(paint_core::wetedge::WetEdge::default());
        }
        if std::env::var("PAINT_BRUSH_BINARY").as_deref() == Ok("1") {
            let b = app.brush;
            app.brushes[b].params.binary = true;
        }
        if let Ok(v) = std::env::var("PAINT_BRUSH_TIP") {
            let b = app.brush;
            app.brushes[b].grain.tip = if v == "none" || v.is_empty() { None } else { Some(v) };
        }
        // Для замеров: включить «渗化»/текстуру/щетину у выбранной кисти.
        if let Ok(v) = std::env::var("PAINT_BRUSH_BLOT") {
            let b = app.brush;
            app.brushes[b].grain.blot_strength = v.parse::<f32>().unwrap_or(0.7).clamp(0.0, 1.0);
        }
        if let Ok(v) = std::env::var("PAINT_BRUSH_TEX") {
            let b = app.brush;
            let g = &mut app.brushes[b].grain;
            g.tex_on = true;
            g.tex = match v.as_str() {
                "" | "none" => TexChoice::None,
                "paper" => TexChoice::Paper,
                "canvas" => TexChoice::Canvas,
                other => TexChoice::File(other.to_string()),
            };
        }
        if let Ok(v) = std::env::var("PAINT_BRUSH_BRISTLE") {
            let b = app.brush;
            app.brushes[b].grain.bristle = if v.is_empty() { None } else { Some(v) };
        }
        // Для замеров остальных ветвей параметров кисти:
        //  - PAINT_BRUSH_SCATTER=<count> (1..=20): россыпь с разбросами размера/угла/сдвига;
        //  - PAINT_BRUSH_SCATTER_COLOR=1: цветной разброс (свой цвет у каждой формы);
        //  - PAINT_BRUSH_PROC=<плотность 0..100>: процедурное зерно;
        //  - PAINT_BRUSH_ERASE=1, PAINT_BRUSH_EFFECT=<режим>, PAINT_BRUSH_HARDNESS=<0..1>,
        //    PAINT_BRUSH_DENSITY=<0..1>, PAINT_BRUSH_SPACING=<доля диаметра>.
        if let Ok(v) = std::env::var("PAINT_BRUSH_SCATTER") {
            let b = app.brush;
            let mut sc = paint_core::scatter::ScatterParams::default();
            sc.on = true;
            sc.count = v.parse::<u8>().unwrap_or(4).clamp(1, 20);
            sc.count_jitter = 0.3;
            sc.scattering = 0.25;
            sc.size_jitter = 0.5;
            sc.angle_jitter = 0.5;
            sc.ratio_jitter = 0.25;
            if std::env::var("PAINT_BRUSH_SCATTER_COLOR").as_deref() == Ok("1") {
                sc.color_on = true;
                sc.each_shape = true;
                sc.fg_bg_jitter = 1.0;
                sc.hue_jitter = 1.0;
                sc.sat_jitter = 0.5;
                sc.bri_jitter = 0.5;
            }
            app.brushes[b].params.scatter = Some(sc);
        }
        if let Ok(v) = std::env::var("PAINT_BRUSH_PROC") {
            let b = app.brush;
            let density = v.parse::<f32>().unwrap_or(50.0).clamp(0.0, 100.0);
            if density > 0.0 {
                let mut p = paint_core::grain::ProcGrain::default();
                p.on = true;
                p.density = density;
                p.size = 100.0;
                p.size_jitter = 20.0;
                p.density_jitter = 30.0;
                p.brightness_jitter = 20.0;
                app.brushes[b].grain.proc = Some(p);
            } else {
                app.brushes[b].grain.proc = None;
            }
        }
        if std::env::var("PAINT_BRUSH_ERASE").as_deref() == Ok("1") {
            let b = app.brush;
            app.brushes[b].params.erase = true;
        }
        if let Ok(v) = std::env::var("PAINT_BRUSH_EFFECT") {
            let b = app.brush;
            let mode = match v.to_ascii_lowercase().as_str() {
                "normal" => paint_core::blend::BlendMode::Normal,
                "screen" => paint_core::blend::BlendMode::Screen,
                "overlay" => paint_core::blend::BlendMode::Overlay,
                _ => paint_core::blend::BlendMode::Multiply,
            };
            app.brushes[b].params.effect = Some(mode);
        }
        if let Ok(v) = std::env::var("PAINT_BRUSH_HARDNESS") {
            let b = app.brush;
            app.brushes[b].params.hardness = v.parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0);
        }
        if let Ok(v) = std::env::var("PAINT_BRUSH_DENSITY") {
            let b = app.brush;
            app.brushes[b].params.density = v.parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0);
        }
        if let Ok(v) = std::env::var("PAINT_BRUSH_SPACING") {
            let b = app.brush;
            app.brushes[b].params.spacing = v.parse::<f32>().unwrap_or(0.0).max(0.0);
        }
        if let Some((w, h)) = std::env::var("PAINT_CANVAS").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))) {
            app.new_canvas(w, h);
            // Для замеров: готовые слои коррекции над первым слоем (PAINT_ADJUST=cmyk,halftone,lineart).
            if let Ok(v) = std::env::var("PAINT_ADJUST") {
                use paint_core::adjust::Adjust;
                let mut list = Vec::new();
                for name in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let a = match name {
                        "cmyk" => Adjust::CmykScreenPrint(paint_core::adjust::CmykScreen { cyan: 40.0, magenta: 40.0, yellow: 40.0, black: 30.0, ..Default::default() }),
                        "cmyk0" => Adjust::CmykScreenPrint(Default::default()),
                        "halftone" => Adjust::Halftone(Default::default()),
                        "lineart" => Adjust::LineArt(Default::default()),
                        "invert" => Adjust::Invert,
                        "poster" => Adjust::Posterize(5),
                        "threshold" => Adjust::Threshold(128),
                        "bright" => Adjust::BrightnessContrast(paint_core::filters::BrightnessContrast { brightness: 40, contrast: 0, depth: 0 }),
                        _ => continue,
                    };
                    let mut layer = paint_core::layer::Layer::new("adj");
                    layer.adjust = Some(a);
                    list.push(layer);
                }
                for l in list {
                    app.doc.layers.push(l);
                }
                app.selected = vec![0];
                app.invalidate_all();
            }
        }
        app.tool = match std::env::var("PAINT_TOOL").as_deref() {
            Ok("move") => Tool::Move,
            Ok("fill") => Tool::Fill,
            Ok("marquee") => Tool::Marquee,
            Ok("lasso") => Tool::Lasso,
            Ok("wand") => Tool::Wand,
            _ => app.tool,
        };
        // PAINT_VIEW=угол[,flip] — поворот и зеркало вида при запуске (для проверок)
        if let Ok(v) = std::env::var("PAINT_VIEW") {
            let mut it = v.split(',');
            app.view_angle = it.next().and_then(|a| a.trim().parse::<f32>().ok()).unwrap_or(0.0).to_radians();
            app.view_flip = it.next().is_some_and(|f| f.trim() == "flip");
        }
        // PAINT_REFERENCE=файл — опорная картинка при запуске (для проверок)
        if let Some(p) = std::env::var_os("PAINT_REFERENCE") {
            app.add_reference(std::path::Path::new(&p));
        }
        // PAINT_ZOOM=k — масштаб при запуске (для проверок), без вписывания в окно
        if let Some(z) = std::env::var("PAINT_ZOOM").ok().and_then(|v| v.parse::<f32>().ok()).filter(|z| *z > 0.0) {
            app.zoom = z;
            app.fit_pending = false;
        }
        // PAINT_LAYER=n — выбрать слой n верхнего уровня; PAINT_LINE_TOOL — инструмент контура
        if let Some(n) = std::env::var("PAINT_LAYER").ok().and_then(|v| v.parse::<usize>().ok()) {
            if n < app.doc.layers.len() {
                app.selected = vec![n];
            }
        }
        app.line_tool = match std::env::var("PAINT_LINE_TOOL").as_deref() {
            Ok("eraser") => LineTool::Eraser,
            Ok("weight") => LineTool::Weight,
            Ok("color") => LineTool::Color,
            Ok("edit") => LineTool::Edit,
            Ok("pressure") => LineTool::Pressure,
            Ok("line") => LineTool::Line,
            Ok("curve") => LineTool::Curve,
            _ => LineTool::Pen,
        };
        // PAINT_LINEWORK=1 — начать на новом слое контура; =shapes — на новом слое фигур (=rect|ellipse|triangle)
        match std::env::var("PAINT_LINEWORK").as_deref() {
            Ok("shapes") | Ok("rect") => app.add_shape_layer(),
            Ok("ellipse") => {
                app.add_shape_layer();
                app.shape_kind = paint_formats::linework::ShapeKind::Ellipse;
            }
            Ok("triangle") => {
                app.add_shape_layer();
                app.shape_kind = paint_formats::linework::ShapeKind::Triangle;
            }
            Ok(_) => app.add_linework_layer(),
            Err(_) => {}
        }
        // PAINT_MODEL=<файл> — новый слой 3D при запуске (для проверок)
        if let Some(m) = std::env::var_os("PAINT_MODEL") {
            app.s3d_new_layer(std::path::Path::new(&m));
        }
        // PAINT_FILTER=hs|bc|gauss — открыть фильтр при запуске (для проверок)
        match std::env::var("PAINT_FILTER").as_deref() {
            Ok("hs") => app.open_filter(FilterKind::HueSaturation),
            Ok("bc") => app.open_filter(FilterKind::BrightnessContrast),
            Ok("gauss") => app.open_filter(FilterKind::GaussianBlur),
            _ => {}
        }
        if std::env::var_os("PAINT_TRANSFORM").is_some() {
            if let Ok(v) = std::env::var("PAINT_SELECT") {
                let n: Vec<f64> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if n.len() == 4 {
                    app.apply_selection(&paint_core::selection::rect(n[0], n[1], n[2], n[3]), Combine::Replace);
                }
            }
            app.begin_transform();
            // PAINT_TRANSFORM=free — сразу свободная деформация
            if std::env::var("PAINT_TRANSFORM").as_deref() == Ok("free") {
                if let Some(t) = app.transform.as_mut() {
                    t.quad = Some(t.corners());
                }
            }
        } else if let Ok(v) = std::env::var("PAINT_SELECT") {
            let n: Vec<f64> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            if n.len() == 4 {
                app.apply_selection(&paint_core::selection::rect(n[0], n[1], n[2], n[3]), Combine::Replace);
            }
        }
        app
    }

    /// Настройки прошлого запуска: кисти, цвета, сглаживание, допуск палочки.
    fn load_settings(&mut self) {
        // своя папка программы (текстуры и отпечатки из кистей CSP, GIMP) — всегда, даже без папки SAI
        paint_core::paper::set_user_dir(settings::dir());
        self.reload_plugins();
        let s = settings::Settings::load();
        // свой список инструментов сетки (без него — сетка по умолчанию)
        if let Some(n) = s.f32("tools.count").map(|v| v as usize).filter(|&n| n > 0 && n < 1000) {
            let tools: Vec<BrushTool> = (0..n)
                .filter_map(|i| {
                    let mut t = ToolKind::from_key(s.str(&format!("tool.{i}.kind"))?)?.new_tool();
                    t.custom = s.str(&format!("tool.{i}.name")).filter(|v| !v.is_empty()).map(str::to_string);
                    t.extra = s.str(&format!("tool.{i}.extra")).unwrap_or("").to_string();
                    t.key = s.str(&format!("tool.{i}.key")).and_then(keys::Binding::parse);
                    t.group = s.f32(&format!("tool.{i}.group")).map_or(0, |v| v as usize);
                    t.lib_id = s.str(&format!("tool.{i}.lib")).filter(|v| !v.is_empty()).map(str::to_string);
                    Some(t)
                })
                .collect();
            if tools.len() == n {
                self.brushes = tools;
                // до групп (1.1) все инструменты — в одной группе
                self.tool_groups = vec![String::from(tr("Основные"))];
            }
        }
        if let Some(n) = s.f32("tool_groups.count").map(|v| v as usize).filter(|&n| (1..=64).contains(&n)) {
            self.tool_groups = (0..n).map(|g| s.str(&format!("tool_groups.{g}")).unwrap_or("").to_string()).collect();
        }
        // вкладки установленной SAI 2 («画具风» и др.) — если их ещё нет в профиле
        add_sai2_groups(&mut self.brushes, &mut self.tool_groups);
        let ng = self.tool_groups.len();
        for b in self.brushes.iter_mut() {
            b.group = b.group.min(ng - 1);
        }
        self.tool_group = s.f32("tool_group").map_or(0, |v| v as usize).min(ng - 1);
        for (i, b) in self.brushes.iter_mut().enumerate() {
            read_tool(b, &s, &format!("brush.{i}."));
            if s.bool(&format!("brush.{i}.has_reserved")) == Some(true) {
                let mut r = b.kind.new_brush();
                paint_brush::read(&mut r, &s, &format!("brush.{i}.reserved."));
                b.reserved = Some(r);
            }
        }
        // Один раз добавляем пластику и листок в старые списки инструментов.
        // Отдельный ключ v2: у части профилей старый флаг уже стоял, но сами инструменты
        // в списке отсутствовали (count был меньше числа записанных tool.N).
        // tools.count может быть меньше, чем реально записанных tool.N: старые
        // профили уже имеют флаг v2, но Liquify/Willow в загруженный список не попали.
        // Поэтому проверяем наличие инструментов, а не только флаг.
        for k in [ToolKind::Liquify, ToolKind::Willow] {
            if !self.brushes.iter().any(|b| b.kind == k) {
                let mut t = k.new_tool();
                t.group = 0;
                self.brushes.push(t);
            }
        }
        // «Обводка и заливка» появилась после старых профилей: добавляем в ту же
        // группу, где лежит ведро, не меняя порядок и ключи уже настроенных инструментов.
        if !self.brushes.iter().any(|b| b.kind == ToolKind::EncloseFill) {
            let group = self
                .brushes
                .iter()
                .find(|b| b.kind == ToolKind::Bucket)
                .map_or(0, |b| b.group)
                .min(self.tool_groups.len().saturating_sub(1));
            let mut t = ToolKind::EncloseFill.new_tool();
            t.group = group;
            self.brushes.push(t);
        }
        if let Some(i) = s.f32("brush").map(|v| v as usize).filter(|&i| i < self.brushes.len()) {
            if std::env::var_os("PAINT_BRUSH").is_none() {
                self.brush = i;
            }
        }
        // Последний выбранный пресет: свой — на вкладке «Свои», встроенный — на вкладке своего
        // типа; карточка подсвечивается, как её оставили. Старые настройки без ключей — как раньше.
        if std::env::var_os("PAINT_BRUSH").is_none() {
            let saved_tab = s.f32("presets.tab").map(|v| v as u8).filter(|&t| t <= 2);
            let mut sel = s.str("presets.sel").map(|v| v.to_string()).filter(|v| !v.is_empty());
            if let Some(id) = &sel {
                if self.presets.get(id).is_some() {
                    // «Свои» — общая категория для всех своих пресетов
                    self.presets_ui.tab = 2;
                } else if let Some(b) = self.presets_ui.builtin.iter().find(|p| &p.id == id) {
                    self.presets_ui.tab = b.brush.params.binary as u8;
                } else {
                    sel = None;
                }
            }
            if sel.is_none() {
                self.presets_ui.tab = saved_tab.unwrap_or(0);
            }
            self.presets_ui.sel = sel;
            // первый кадр панели не должен сбросить восстановленную вкладку по номеру инструмента
            self.tab_brush = self.brush;
        }
        for c in 0..3 {
            s.read_f32(&format!("color.{c}"), &mut self.hsv[c]);
        }
        if let (Some(r), Some(g), Some(b)) = (s.f32("back.r"), s.f32("back.g"), s.f32("back.b")) {
            self.back = Color32::from_rgb(r as u8, g as u8, b as u8);
        }
        if let Some(l) = s.str("stabilizer") {
            if let Some(v) = paint_core::stabilizer::Level::all().into_iter().find(|v| v.label() == l) {
                self.stabilizer = v;
            }
        }
        for (a, id, _, _) in keys::ALL {
            if let Some(v) = s.str(&format!("key.{id}")) {
                self.keymap.insert(a, if v == "none" { None } else { keys::Binding::parse(v) });
            }
        }
        s.read_bool("check_updates", &mut self.check_updates);
        self.custom.load(&s);
        s.read_bool("dark_theme", &mut self.dark_theme);
        s.read_bool("pixel_grid", &mut self.pixel_grid);
        s.read_bool("wrap_around", &mut self.wrap_around);
        {
            let wm = &mut self.watermark;
            s.read_bool("wm.on", &mut self.watermark_on);
            if let Some(v) = s.str("wm.text") {
                wm.text = v.to_string();
            }
            if let Some(v) = s.str("wm.image") {
                wm.image = (!v.is_empty()).then(|| PathBuf::from(v));
            }
            if let Some(v) = s.str("wm.font").filter(|v| !v.is_empty()) {
                wm.font = v.to_string();
            }
            if let Some(n) = s.str("wm.color").and_then(|v| u32::from_str_radix(v, 16).ok()) {
                wm.color = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
            }
            s.read_f32("wm.opacity", &mut wm.opacity);
            s.read_f32("wm.size", &mut wm.size);
            s.read_f32("wm.margin", &mut wm.margin);
            if let Some(p) = s.str("wm.place").and_then(paint_formats::watermark::Place::from_key) {
                wm.place = p;
            }
        }
        if let Some(v) = s.f32("symmetry") {
            self.symmetry = (v as u8).min(4);
        }
        if let Some(v) = s.f32("sym_n") {
            self.sym_n = (v as u8).clamp(1, 20);
        }
        if let Some(v) = s.f32("sym_mirror") {
            self.sym_mirror = v != 0.0;
        }
        if let Some(v) = s.f32("sym_angle") {
            self.sym_angle = v.clamp(-360.0, 360.0);
        }
        sai_ui::set_dark(self.dark_theme);
        if let Some(v) = s.bool("key_hints") {
            keys::set_hints(v);
        }
        if let Some(v) = s.f32("ui_scale") {
            self.win.ui_scale = v.clamp(1.0, 2.0);
        }
        s.read_bool("tools_right", &mut self.win.tools_right);
        for (i, k) in SHOW_KEYS.iter().enumerate() {
            s.read_bool(k, &mut self.win.show[i]);
        }
        for (i, k) in SHOW_KEYS[..4].iter().enumerate() {
            s.read_bool(&format!("separate_{k}"), &mut self.win.separate[i]);
        }
        s.read_bool("viewer.always", &mut self.always_viewer);
        if let Some(m) = s.str("viewer.marks") {
            self.viewer_marks = m.split('\u{1f}').filter(|x| !x.is_empty()).map(PathBuf::from).collect();
        }
        self.viewer_dir = s.str("viewer.dir").map(PathBuf::from);
        if let Some(v) = s.str("viewer.view").and_then(|v| v.parse::<u16>().ok()) {
            self.viewer_view = ((v >> 8) as u8, v as u8);
        }
        let o = &mut self.opts;
        for (k, v) in [("opt.dbl_props", &mut o.dbl_props), ("opt.swap_zoom", &mut o.swap_zoom), ("opt.esc_nav", &mut o.esc_nav), ("opt.size_relative", &mut o.size_relative), ("opt.spring_tools", &mut o.spring_tools), ("opt.spring_color", &mut o.spring_color), ("opt.spring_funcs", &mut o.spring_funcs), ("opt.duplex_revert", &mut o.duplex_revert), ("opt.popup_palette", &mut o.popup_palette), ("opt.psd16", &mut o.psd16), ("opt.psd_exact", &mut o.psd_exact)] {
            s.read_bool(k, v);
        }
        for (k, v) in [("opt.spring_ms", &mut o.spring_ms), ("opt.move_guard_ms", &mut o.move_guard_ms), ("opt.history_mb", &mut o.history_mb), ("opt.recovery_min", &mut o.recovery_min)] {
            if let Some(n) = s.str(k).and_then(|t| t.parse().ok()) {
                *v = n;
            }
        }
        if let Some(v) = s.f32("opt.btn_middle") {
            o.btn_middle = (v as u8).min(4);
        }
        if let Some(v) = s.f32("opt.btn_right") {
            o.btn_right = (v as u8).min(4);
        }
        if let Some(v) = s.bool("opt.wintab") {
            o.wintab = v;
        }
        if let Some(v) = s.f32("opt.min_pressure") {
            o.min_pressure = v.clamp(0.0, 0.9);
        }
        if let Some(v) = s.str("opt.pressure_curve") {
            let n: Vec<f32> = v.split(',').filter_map(|t| t.trim().parse().ok()).collect();
            if let [x1, y1, x2, y2] = n[..] {
                o.pressure_curve.points = [[x1, y1], [x2, y2]];
            }
        }
        paint_core::history_disk::set_ram_budget(self.opts.history_mb as usize * (1 << 20));
        s.read_bool("layers_right", &mut self.win.layers_right);
        s.read_bool("dock_ui", &mut self.win.dock);
        self.dock = s.str("dock_layout").and_then(dock::parse).unwrap_or_else(|| dock::default_layout(self.win.tools_right, self.win.layers_right));
        self.dock_saved = self.dock_text();
        s.read_bool("dot_cursor", &mut self.win.dot_cursor);
        s.read_bool("brush_circle", &mut self.win.brush_circle);
        s.read_bool("size_numbers", &mut self.win.size_numbers);
        if let Some(v) = s.f32("lib.card") {
            self.lib_win.card = v.clamp(100.0, 260.0);
        }
        s.read_bool("lib.list", &mut self.lib_win.list);
        s.read_bool("lib.separate", &mut self.lib_win.separate);
        s.read_bool("lib.on_top", &mut self.lib_win.on_top);
        s.read_bool("presets.open", &mut self.presets_ui.open);
        s.read_bool("params.open", &mut self.params_open);
        if let Some(v) = s.f32("params.tab") {
            self.bp_tab = (v as u8).min(7);
        }
        // высота окна «Параметры кисти», выставленная тягой за нижнюю полоску
        if let Some(v) = s.f32("params.h") {
            self.bp_h = Some(v.clamp(160.0, 4000.0));
        }
        s.read_bool("size_list_bottom", &mut self.win.size_list_bottom);
        if let Some(v) = s.f32("hsv_mode") {
            self.win.hsv_mode = (v as u8).min(2);
        }
        if let Some(v) = s.f32("swatch_size") {
            self.win.swatch_size = (v as u8).min(2);
        }
        if let Some(n) = s.f32("canvas_preset.count").map(|v| v as usize).filter(|&n| n <= 200) {
            let loaded: Vec<(String, u32, u32)> = (0..n)
                .filter_map(|i| {
                    let v = s.str(&format!("canvas_preset.{i}"))?;
                    let mut it = v.rsplitn(3, '|');
                    let h: u32 = it.next()?.parse().ok()?;
                    let w: u32 = it.next()?.parse().ok()?;
                    Some((it.next()?.to_string(), w.clamp(1, MAX_SIDE), h.clamp(1, MAX_SIDE)))
                })
                .collect();
            // Старые settings.txt хранят чужие заготовки (512×512 и т.п.). В C3 первые
            // четыре всегда A4/A3/正方形/4K; если это не так — заменяем весь список.
            const C3: [(&str, u32, u32); 4] =
                [("A4", 2480, 3508), ("A3", 4961, 3508), ("正方形", 3000, 3000), ("4K", 3840, 2160)];
            let c3_ok = loaded.len() >= 4
                && loaded[..4]
                    .iter()
                    .zip(C3.iter())
                    .all(|((n, w, h), (cn, cw, ch))| n == cn && w == cw && h == ch);
            self.canvas_presets = if c3_ok {
                loaded
            } else {
                C3.iter().map(|(n, w, h)| (n.to_string(), *w, *h)).collect()
            };
        }
        if let (Some(w), Some(h)) = (s.f32("new_width"), s.f32("new_height")) {
            self.new_size = [(w as u32).clamp(1, MAX_SIDE), (h as u32).clamp(1, MAX_SIDE)];
        }
        if let Some(v) = s.str("new_paper") {
            self.new_paper = v.to_string();
        }
        if let (Some(c), Some(r)) = (s.f32("grid_cols"), s.f32("grid_rows")) {
            self.grid_div = [c.clamp(1.0, 32.0) as u8, r.clamp(1.0, 32.0) as u8];
        }
        if let Some(v) = s.bool("grid_blend") {
            self.grid_blend = v;
        }
        if let Some(v) = s.f32("transform_perspective") {
            self.transform_perspective = v.clamp(0.0, 100.0) as u8;
        }
        s.read_bool("lasso_polygon", &mut self.lasso_polygon);
        s.read_bool("lasso_aa", &mut self.lasso_aa);
        s.read_bool("gradient_circle", &mut self.grad_opts.circle);
        s.read_bool("gradient_transparent", &mut self.grad_opts.to_transparent);
        s.read_bool("gradient_reverse", &mut self.grad_opts.reverse);
        s.read_bool("gradient_s_curve", &mut self.grad_opts.s_curve);
        self.lassofill.load(&s);
        self.enclosefill.load(&s);
        if let Some(v) = s.f32("liquify.mode") {
            self.liquify_mode = v.clamp(0.0, 2.0) as u8;
        }
        if let Some(v) = s.f32("liquify.target") {
            self.liquify_target = v.clamp(0.0, 2.0) as u8;
        }
        if let Some(v) = s.f32("willow.opacity") {
            self.willow_opacity = v.clamp(0.0, 100.0) as u8;
        }
        if let Some(v) = s.f32("willow.jitter") {
            self.willow_jitter = v.clamp(0.0, 100.0) as u8;
        }
        s.read_bool("willow.aa", &mut self.willow_aa);
        s.read_bool("willow.closed", &mut self.willow_closed);
        if let Some(v) = s.bool("fill_omissions") {
            self.fill_omissions = v;
        }
        if let Some(t) = s.f32("fill_gap") {
            self.fill_gap = t.clamp(0.0, 20.0) as u32;
        }
        if let Some(t) = s.f32("fill_expand") {
            self.fill_expand = t.clamp(0.0, 10.0) as u32;
        }
        if let Some(t) = s.f32("wand_tolerance") {
            self.wand_tolerance = t.clamp(0.0, 255.0) as u8;
        }
        // до 1.4.1 недавние цвета писались под тем же ключом «recent.N»: шесть знаков hex — не файл
        let is_color = |v: &str| v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit());
        self.recent = (0..10).filter_map(|i| s.str(&format!("recent.{i}")).filter(|v| !v.is_empty() && !is_color(v)).map(PathBuf::from)).collect();
        self.home_calendar.set_loaded_folder(s.str("home.folder").unwrap_or("").to_string());
        if let Some(p) = s.str("open_path") {
            if self.open_path.is_empty() {
                self.open_path = p.to_string();
            }
        }
        for (i, v) in self.color_views.iter_mut().enumerate() {
            s.read_bool(&format!("color_view.{i}"), v);
        }
        let hex = |v: &str| u32::from_str_radix(v, 16).ok().map(|n| Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8));
        for (r, row) in self.mixer.iter_mut().enumerate() {
            for (e, c) in row.iter_mut().enumerate() {
                if let Some(v) = s.str(&format!("mixer.{r}.{e}")).and_then(hex) {
                    *c = v;
                }
            }
        }
        self.recent_colors = (0..RECENT_COLORS).filter_map(|i| s.str(&format!("recent_color.{i}")).and_then(hex)).collect();
        if self.recent_colors.is_empty() {
            self.recent_colors = (0..RECENT_COLORS).filter_map(|i| s.str(&format!("recent.{i}")).filter(|v| is_color(v)).and_then(hex)).collect();
        }
        for (i, c) in self.swatches.iter_mut().enumerate() {
            *c = s.str(&format!("swatch.{i}")).and_then(hex);
        }
        if let Some(n) = s.f32("swatch_set.count").map(|v| v as usize).filter(|&n| (1..=100).contains(&n)) {
            self.swatch_sets = (0..n)
                .map(|k| {
                    let name = s.str(&format!("swatch_set.{k}.name")).unwrap_or("").to_string();
                    let mut cols: Vec<Option<Color32>> = s.str(&format!("swatch_set.{k}.colors")).unwrap_or("").split(',').map(hex).collect();
                    cols.resize(SWATCHES, None);
                    (name, cols)
                })
                .collect();
            self.swatch_set = s.f32("swatch_set.cur").map_or(0, |v| v as usize).min(n - 1);
        }
        self.swatch_sets[self.swatch_set].1 = self.swatches.clone();
        for (k, v) in s.prefixed("asset_group.") {
            self.asset_groups.insert(k, v);
        }
    }

    /// Раз в 3 минуты, если были правки, записать копии всех холстов в фоне
    /// (`recovery/recovery-*.sai2`). Одна копия на документ: несколько работ —
    /// несколько копий, все они видны на стартовой странице.
    fn autosave(&mut self) {
        use std::sync::atomic::Ordering;
        let any_dirty = self.dirty || self.tabs.iter().flatten().any(|t| t.dirty);
        if any_dirty {
            self.recovery_dirty = true;
        }
        // PAINT_AUTOSAVE_SECS — другой промежуток (для проверок)
        let every = std::env::var("PAINT_AUTOSAVE_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(self.opts.recovery_min.max(1) as u64 * 60);
        if !self.recovery_dirty || self.recovery_at.elapsed() < Duration::from_secs(every) {
            return;
        }
        if self.live.is_some() || self.transform.is_some() || self.filter.is_some() || self.move_drag.is_some() {
            return;
        }
        let Some(dir) = recovery_dir() else { return };
        let session = self.recovery_session.clone();
        // Снимки делаем до запуска потока: документы остаются в интерфейсе.
        let mut jobs: Vec<(PathBuf, PathBuf, String, Document)> = Vec::new();
        let mut collect = |dirty: bool, file: Option<&PathBuf>, doc: &Document| {
            if !dirty || doc.width.max(doc.height) <= 1 {
                return;
            }
            let key = recovery_key(file.map(PathBuf::as_path), doc, &session);
            let copy = dir.join(format!("recovery-{key}.sai2"));
            let info = copy.with_extension("txt");
            let original = file.map(|f| f.display().to_string()).unwrap_or_default();
            jobs.push((copy, info, original, doc.snapshot()));
        };
        collect(self.dirty, self.file.as_ref(), &self.doc);
        for t in self.tabs.iter().flatten() {
            collect(t.dirty, t.file.as_ref(), &t.doc);
        }
        if jobs.is_empty() {
            self.recovery_dirty = false;
            return;
        }
        if self.recovery_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        self.recovery_at = Instant::now();
        self.recovery_dirty = false;
        let busy = self.recovery_busy.clone();
        self.recovery_job = Some(std::thread::spawn(move || {
            let _ = std::fs::create_dir_all(&dir);
            for (copy, info, original, doc) in jobs {
                if paint_formats::sai2_write::save(&doc, &copy).is_ok() {
                    let _ = std::fs::write(&info, format!("{original}\nsession={session}\n"));
                }
            }
            busy.store(false, Ordering::SeqCst);
        }));
    }

    /// Сохранённая работа больше не «несохранённая»: убираем её копию, чтобы она
    /// не висела в нижней полосе восстановления как отдельное произведение.
    fn drop_recovery_key(&mut self, key: &str) {
        let Some(dir) = recovery_dir() else { return };
        let copy = dir.join(format!("recovery-{key}.sai2"));
        let _ = std::fs::remove_file(&copy);
        let _ = std::fs::remove_file(copy.with_extension("txt"));
        self.recovery_strip.forget(&copy);
        self.recovery.retain(|e| e.file != copy);
    }

    /// Общие переключатели меню: одинаково для Windows и macOS, чтобы состояние
    /// и запись настроек не расходились между платформами.
    fn set_panel_show(&mut self, i: usize, on: bool) {
        if let Some(v) = self.win.show.get_mut(i) {
            *v = on;
            self.save_settings();
        }
    }

    fn set_panel_separate(&mut self, i: usize, on: bool) {
        if let Some(v) = self.win.separate.get_mut(i) {
            *v = on;
            self.save_settings();
        }
    }

    fn set_ui_scale(&mut self, z: f32) {
        self.win.ui_scale = z;
    }

    fn set_dark_theme(&mut self, on: bool, ctx: &egui::Context) {
        self.dark_theme = on;
        sai_ui::set_dark(on);
        sai_ui::apply_style(ctx);
        let mut s = settings::Settings::load();
        s.set("dark_theme", on as u8);
        s.save();
    }

    fn set_language(&mut self, code: &'static str, ctx: &egui::Context) {
        i18n::set(code);
        i18n::install_fonts(ctx);
        let mut s = settings::Settings::load();
        s.set("lang", code);
        s.save();
    }

    fn set_key_hints(&mut self, on: bool) {
        keys::set_hints(on);
        let mut s = settings::Settings::load();
        s.set("key_hints", on as u8);
        s.save();
    }

    fn save_settings(&self) {
        // пока стыкуемые панели рисуются, дерево вкладок вынуто — записать после, см. `finish_panels`
        if self.panels_busy.get() {
            self.save_later.set(true);
            return;
        }
        let mut s = settings::Settings::load();
        // В старых настройках мог остаться выбор рисовалки окна (`glow`); теперь только wgpu.
        s.remove("renderer_v2");
        s.set("tools.count", self.brushes.len());
        s.set("tools.liquify_willow", 1);
        s.set("tools.liquify_willow_v2", 1);
        for (i, b) in self.brushes.iter().enumerate() {
            s.set(&format!("tool.{i}.kind"), b.kind.key());
            s.set(&format!("tool.{i}.name"), b.custom.as_deref().unwrap_or(""));
            s.set(&format!("tool.{i}.extra"), &b.extra);
            s.set(&format!("tool.{i}.key"), b.key.map_or(String::new(), |k| k.text()));
            s.set(&format!("tool.{i}.group"), b.group);
            s.set(&format!("tool.{i}.lib"), b.lib_id.as_deref().unwrap_or(""));
        }
        for (i, b) in self.brushes.iter().enumerate() {
            write_tool(b, &mut s, &format!("brush.{i}."));
            s.set(&format!("brush.{i}.has_reserved"), b.reserved.is_some() as u8);
            if let Some(r) = &b.reserved {
                paint_brush::write(r, &mut s, &format!("brush.{i}.reserved."));
            }
        }
        s.set("brush", self.brush);
        // последний выбранный пресет и вкладка панели: при запуске подсвечивается он же
        s.set("presets.tab", self.presets_ui.tab);
        s.set("presets.sel", self.presets_ui.sel.as_deref().unwrap_or(""));
        s.set("tool_groups.count", self.tool_groups.len());
        for (g, n) in self.tool_groups.iter().enumerate() {
            s.set(&format!("tool_groups.{g}"), n);
        }
        s.set("tool_group", self.tool_group);
        for c in 0..3 {
            s.set(&format!("color.{c}"), self.hsv[c]);
        }
        s.set("back.r", self.back.r());
        s.set("back.g", self.back.g());
        s.set("back.b", self.back.b());
        s.set("stabilizer", self.stabilizer.label());
        s.set("wand_tolerance", self.wand_tolerance);
        self.lassofill.save(&mut s);
        self.enclosefill.save(&mut s);
        s.set("liquify.target", self.liquify_target);
        s.set("liquify.mode", self.liquify_mode);
        s.set("willow.opacity", self.willow_opacity);
        s.set("willow.jitter", self.willow_jitter);
        s.set("willow.aa", self.willow_aa as u8);
        s.set("willow.closed", self.willow_closed as u8);
        s.set("fill_gap", self.fill_gap);
        s.set("fill_omissions", self.fill_omissions as u8);
        s.set("fill_expand", self.fill_expand);
        s.set("transform_perspective", self.transform_perspective);
        s.set("grid_cols", self.grid_div[0]);
        s.set("grid_rows", self.grid_div[1]);
        s.set("grid_blend", self.grid_blend as u8);
        let w = &self.win;
        s.set("ui_scale", w.ui_scale);
        s.set("tools_right", w.tools_right as u8);
        for (i, k) in SHOW_KEYS.iter().enumerate() {
            s.set(k, w.show[i] as u8);
        }
        for (i, k) in SHOW_KEYS[..4].iter().enumerate() {
            s.set(&format!("separate_{k}"), w.separate[i] as u8);
        }
        s.set("viewer.always", self.always_viewer as u8);
        s.set("viewer.marks", self.viewer_marks.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\u{1f}"));
        if let Some(d) = &self.viewer_dir {
            s.set("viewer.dir", d.display());
        }
        s.set("viewer.view", ((self.viewer_view.0 as u16) << 8) | self.viewer_view.1 as u16);
        let o = self.opts;
        for (k, v) in [("opt.dbl_props", o.dbl_props), ("opt.swap_zoom", o.swap_zoom), ("opt.esc_nav", o.esc_nav), ("opt.size_relative", o.size_relative), ("opt.spring_tools", o.spring_tools), ("opt.spring_color", o.spring_color), ("opt.spring_funcs", o.spring_funcs), ("opt.duplex_revert", o.duplex_revert), ("opt.popup_palette", o.popup_palette), ("opt.psd16", o.psd16), ("opt.psd_exact", o.psd_exact)] {
            s.set(k, v as u8);
        }
        for (k, v) in [("opt.spring_ms", o.spring_ms), ("opt.move_guard_ms", o.move_guard_ms), ("opt.history_mb", o.history_mb), ("opt.recovery_min", o.recovery_min)] {
            s.set(k, v);
        }
        let [[x1, y1], [x2, y2]] = o.pressure_curve.points;
        s.set("opt.pressure_curve", format!("{x1:.3},{y1:.3},{x2:.3},{y2:.3}"));
        s.set("opt.min_pressure", o.min_pressure);
        s.set("opt.wintab", o.wintab as u8);
        s.set("opt.btn_middle", o.btn_middle);
        s.set("opt.btn_right", o.btn_right);
        s.set("layers_right", w.layers_right as u8);
        s.set("dock_ui", w.dock as u8);
        s.set("dock_layout", self.dock_text());
        s.set("dot_cursor", w.dot_cursor as u8);
        s.set("brush_circle", w.brush_circle as u8);
        s.set("size_numbers", w.size_numbers as u8);
        s.set("lib.card", self.lib_win.card);
        s.set("lib.list", self.lib_win.list as u8);
        s.set("lib.separate", self.lib_win.separate as u8);
        s.set("lib.on_top", self.lib_win.on_top as u8);
        s.set("presets.open", self.presets_ui.open as u8);
        s.set("params.open", self.params_open as u8);
        s.set("params.tab", self.bp_tab);
        s.set("params.h", self.bp_h.unwrap_or(Self::BP_H_DEFAULT));
        s.set("size_list_bottom", w.size_list_bottom as u8);
        s.remove("size_list_top");
        s.set("hsv_mode", w.hsv_mode);
        s.set("swatch_size", w.swatch_size);
        s.set("canvas_preset.count", self.canvas_presets.len());
        for (i, (n, w, h)) in self.canvas_presets.iter().enumerate() {
            s.set(&format!("canvas_preset.{i}"), format!("{}|{w}|{h}", n.replace('|', "/")));
        }
        s.set("new_width", self.new_size[0]);
        s.set("new_height", self.new_size[1]);
        s.set("new_paper", self.new_paper.clone());
        s.set("lasso_polygon", self.lasso_polygon);
        s.set("lasso_aa", self.lasso_aa);
        s.set("gradient_circle", self.grad_opts.circle);
        s.set("gradient_transparent", self.grad_opts.to_transparent);
        s.set("gradient_reverse", self.grad_opts.reverse);
        s.set("gradient_s_curve", self.grad_opts.s_curve);
        s.set("check_updates", self.check_updates as u8);
        s.set("dark_theme", self.dark_theme as u8);
        self.custom.save(&mut s);
        s.set("pixel_grid", self.pixel_grid as u8);
        s.set("wrap_around", self.wrap_around as u8);
        {
            let wm = &self.watermark;
            s.set("wm.on", self.watermark_on as u8);
            s.set("wm.text", &wm.text);
            s.set("wm.image", wm.image.as_ref().map(|p| p.display().to_string()).unwrap_or_default());
            s.set("wm.font", &wm.font);
            s.set("wm.color", format!("{:02x}{:02x}{:02x}", wm.color[0], wm.color[1], wm.color[2]));
            s.set("wm.opacity", wm.opacity);
            s.set("wm.size", wm.size);
            s.set("wm.margin", wm.margin);
            s.set("wm.place", wm.place.key());
        }
        s.set("symmetry", self.symmetry);
        s.set("sym_n", self.sym_n);
        s.set("sym_mirror", self.sym_mirror as u8);
        s.set("sym_angle", self.sym_angle);
        for (a, id, _, _) in keys::ALL {
            let v = self.keymap.get(&a).copied().flatten().map_or_else(|| "none".to_string(), |b| b.text());
            s.set(&format!("key.{id}"), v);
        }
        s.set("open_path", &self.open_path);
        for i in 0..10 {
            s.set(&format!("recent.{i}"), self.recent.get(i).map_or(String::new(), |p| p.display().to_string()));
        }
        s.set("home.folder", self.home_calendar.folder());
        for (i, v) in self.color_views.iter().enumerate() {
            s.set(&format!("color_view.{i}"), *v as u8);
        }
        let hex = |c: Color32| format!("{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
        for (r, row) in self.mixer.iter().enumerate() {
            for (e, c) in row.iter().enumerate() {
                s.set(&format!("mixer.{r}.{e}"), hex(*c));
            }
        }
        for i in 0..RECENT_COLORS {
            match self.recent_colors.get(i) {
                Some(c) => s.set(&format!("recent_color.{i}"), hex(*c)),
                None => s.remove(&format!("recent_color.{i}")),
            }
        }
        for (i, c) in self.swatches.iter().enumerate() {
            match c {
                Some(c) => s.set(&format!("swatch.{i}"), hex(*c)),
                None => s.remove(&format!("swatch.{i}")),
            }
        }
        let mut sets = self.swatch_sets.clone();
        if let Some(cur) = sets.get_mut(self.swatch_set) {
            cur.1 = self.swatches.clone();
        }
        s.set("swatch_set.count", sets.len());
        s.set("swatch_set.cur", self.swatch_set);
        for (k, (name, cols)) in sets.iter().enumerate() {
            s.set(&format!("swatch_set.{k}.name"), name);
            s.set(&format!("swatch_set.{k}.colors"), cols.iter().map(|c| c.map_or(String::new(), hex)).collect::<Vec<_>>().join(","));
        }
        for (k, g) in &self.asset_groups {
            s.set(&format!("asset_group.{k}"), g);
        }
        s.save();
        crate::layer_style::save_last_adjusts();
    }

    /// Форма и текстура инструмента `tool` для нового штриха (файлы ищутся в папке SAI).
    /// Копировать (и вырезать) рисунок текущего слоя в пределах выделения, как Ctrl+C в SAI;
    /// без выделения — весь рисунок слоя. `bounds` — «Копировать по границам выделения»:
    /// прямоугольник выделения целиком, без мягкого края.
    fn copy(&mut self, cut: bool, bounds: bool) {
        let Some(layer) = self.doc.layer(&self.selected) else { return };
        if layer.children.is_some() {
            self.status = String::from(tr("Копируется рисунок обычного слоя"));
            return;
        }
        let sel = &self.doc.selection;
        let whole = sel.is_empty();
        let area = if whole { paint_core::selection::content_bounds(&layer.pixels) } else { sel.bounds() };
        let Some((x0, y0, x1, y1)) = area.map(|(a, b, c, d)| (a.max(0), b.max(0), c.min(self.doc.width as i32), d.min(self.doc.height as i32))).filter(|b| b.0 < b.2 && b.1 < b.3) else {
            self.status = String::from(tr("Нечего копировать"));
            return;
        };
        let (w, h) = ((x1 - x0) as u32, (y1 - y0) as u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in y0..y1 {
            for x in x0..x1 {
                let p = layer.pixels.get(x, y);
                let k = if whole || bounds { paint_core::pixel::ONE } else { sel.amount(x, y) };
                let p = p.map(|c| ((c as u32 * k + paint_core::pixel::ONE / 2) / paint_core::pixel::ONE) as u16);
                rgba.extend(paint_core::pixel::to_rgba8(p));
            }
        }
        self.clip.set_image(&clip::Image { width: w, height: h, rgba });
        self.clip_own = Some((x0, y0, w, h));
        if cut {
            self.layer_action(LayerAction::Clear);
        }
        self.status = trf("Скопировано {0}×{1}", &[&w, &h]);
    }

    /// Вставить картинку из буфера новым слоем над текущим, как Ctrl+V в SAI: своё — на то же
    /// место, чужое — посередине холста. Потом — инструмент «Перемещение».
    fn paste(&mut self) {
        let Some(img) = self.clip.get_image() else {
            self.status = String::from(tr("В буфере обмена нет картинки"));
            return;
        };
        let (x, y) = match self.clip_own {
            Some((x, y, w, h)) if (w, h) == (img.width, img.height) => (x, y),
            _ => ((self.doc.width as i32 - img.width as i32) / 2, (self.doc.height as i32 - img.height as i32) / 2),
        };
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        let n = count_layers(&self.doc.layers) + 1;
        let mut layer = Layer::new(&trf("Слой{0}", &[&n]));
        for (i, px) in img.rgba.as_chunks::<4>().0.iter().enumerate() {
            if px[3] > 0 {
                let (dx, dy) = ((i as u32 % img.width) as i32, (i as u32 / img.width) as i32);
                layer.pixels.set(x + dx, y + dy, paint_core::pixel::from_rgba8(*px));
            }
        }
        let mut path = self.selected.clone();
        let index = path.pop().map_or(0, |i| i + 1);
        path.push(index);
        let keys = self.doc.insert_layer(&path, layer);
        self.selected = path;
        self.after_structure(keys);
        self.tool = Tool::Move;
        self.dirty = true;
        self.status = trf("Вставлено {0}×{1}", &[&img.width, &img.height]);
    }

    /// «Холст из буфера обмена»: новый холст размером с картинку буфера.
    fn canvas_from_clipboard(&mut self) {
        let Some(img) = self.clip.get_image() else {
            self.status = String::from(tr("В буфере обмена нет картинки"));
            return;
        };
        self.new_canvas(img.width, img.height);
        for (i, px) in img.rgba.as_chunks::<4>().0.iter().enumerate() {
            if px[3] > 0 {
                let (x, y) = ((i as u32 % img.width) as i32, (i as u32 / img.width) as i32);
                self.doc.layers[0].pixels.set(x, y, paint_core::pixel::from_rgba8(*px));
            }
        }
        self.invalidate_all();
    }

    /// Правый щелчок по сетке инструментов: добавить, копия, удалить, свойства.
    fn grid_action(&mut self, i: usize, act: GridAction) {
        match act {
            GridAction::ToGroup(g) => {
                self.brushes[i].group = g;
            }
            GridAction::Add(k) => {
                let mut t = k.new_tool();
                t.group = self.tool_group;
                self.brushes.push(t);
                self.brush = self.brushes.len() - 1;
                self.tool = Tool::Brush;
            }
            GridAction::Duplicate => {
                let src = &self.brushes[i];
                let copy = BrushTool { brush: src.brush.clone(), key: None, reserved: src.reserved.clone(), before_restore: None, group: src.group, lib_id: None };
                self.brushes.insert(i + 1, copy);
                if self.brush > i {
                    self.brush += 1;
                }
            }
            GridAction::Delete => {
                if self.brushes.len() > 1 {
                    self.brushes.remove(i);
                    if self.brush > i || self.brush >= self.brushes.len() {
                        self.brush = self.brush.saturating_sub(1);
                    }
                }
            }
            GridAction::Save => self.ask_save_brush(Some(i)),
            GridAction::Reserve => {
                let t = &mut self.brushes[i];
                t.reserved = Some(t.brush.clone());
                self.status = String::from(tr("Настройки инструмента запомнены"));
            }
            GridAction::Restore => {
                let t = &mut self.brushes[i];
                if let Some(r) = t.reserved.clone() {
                    // имя, подпись и вид — те же; возвращаются настройки
                    let (custom, extra) = (t.brush.custom.clone(), t.brush.extra.clone());
                    t.before_restore = Some(std::mem::replace(&mut t.brush, r));
                    t.brush.custom = custom;
                    t.brush.extra = extra;
                    self.status = String::from(tr("Настройки инструмента возвращены"));
                }
            }
            GridAction::UndoRestore => {
                let t = &mut self.brushes[i];
                if let Some(b) = t.before_restore.take() {
                    t.brush = b;
                    self.status = String::from(tr("Возврат настроек отменён"));
                }
            }
            GridAction::Property => {
                let t = &self.brushes[i];
                self.tool_props = Some((i, t.title(), t.extra.clone(), t.key));
            }
        }
    }

    /// Вкладки групп инструментов над сеткой (SAI 2020+): выбор, правый щелчок — новая группа,
    /// переименовать, удалить (инструменты удалённой группы переходят в первую).
    fn tool_group_tabs(&mut self, ui: &mut egui::Ui) {
        if self.tab_brush != self.brush {
            self.tab_brush = self.brush;
            if let Some(b) = self.brushes.get(self.brush) {
                self.tool_group = b.group.min(self.tool_groups.len().saturating_sub(1));
            }
        }
        let mut act: Option<(usize, u8)> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let cols = self.tool_groups.len().min(4).max(1) as f32;
            let tab_w = ((ui.available_width() - 2.0 * (cols - 1.0)) / cols).max(28.0);
            for (g, name) in self.tool_groups.iter().enumerate() {
                let r = sai_ui::tab_button(ui, name, self.tool_group == g, tab_w);
                if r.clicked() {
                    act = Some((g, 0));
                }
                r.context_menu(|ui| {
                    if ui.add(menu_icons::button("Новая группа")).clicked() {
                        act = Some((g, 1));
                        ui.close_menu();
                    }
                    ui.menu_button(menu_icons::label("Группа как в SAI 2"), |ui| {
                        for (k, (name, _)) in paint_brush::sai2_tool::PRESET_GROUPS.iter().enumerate() {
                            if ui.button(*name).clicked() {
                                act = Some((k, 10));
                                ui.close_menu();
                            }
                        }
                    });
                    if ui.add(menu_icons::button("Переименовать…")).clicked() {
                        act = Some((g, 2));
                        ui.close_menu();
                    }
                    if ui.add_enabled(self.tool_groups.len() > 1, menu_icons::button("Удалить группу")).clicked() {
                        act = Some((g, 3));
                        ui.close_menu();
                    }
                });
            }
        });
        match act {
            Some((g, 0)) => self.tool_group = g,
            Some((_, 1)) => {
                self.tool_groups.push(trf("Группа {0}", &[&(self.tool_groups.len() + 1)]));
                self.tool_group = self.tool_groups.len() - 1;
            }
            Some((g, 2)) => self.group_rename = Some((g, self.tool_groups[g].clone())),
            Some((k, 10)) => {
                // готовая группа SAI 2: «Ver.1» или «Artistic»
                let name = paint_brush::sai2_tool::PRESET_GROUPS[k].0.to_string();
                self.tool_groups.push(name);
                let group = self.tool_groups.len() - 1;
                let mut tools = paint_brush::sai2_tool::preset_group(k);
                tools.sort_by_key(|t| t.0);
                for (_, mut brush) in tools {
                    brush.extra = "SAI 2".to_string();
                    self.brushes.push(BrushTool { brush, key: None, reserved: None, before_restore: None, group, lib_id: None });
                }
                self.tool_group = group;
            }
            Some((g, 3)) if self.tool_groups.len() > 1 => {
                self.tool_groups.remove(g);
                for b in self.brushes.iter_mut() {
                    if b.group == g {
                        b.group = 0;
                    } else if b.group > g {
                        b.group -= 1;
                    }
                }
                self.tool_group = self.tool_group.min(self.tool_groups.len() - 1);
            }
            _ => {}
        }
        if let Some((g, mut name)) = self.group_rename.take() {
            let mut keep = true;
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(120.0));
                if ui.button("OK").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                    if let (Some(n), false) = (self.tool_groups.get_mut(g), name.trim().is_empty()) {
                        *n = name.trim().to_string();
                    }
                    keep = false;
                }
            });
            if keep {
                self.group_rename = Some((g, name));
            }
        }
    }

    /// Вид текущего инструмента сетки.
    fn kind(&self) -> ToolKind {
        self.brushes[self.brush].kind
    }

    /// Ластик для обратного конца пера: первый ластик сетки (без него — текущий инструмент).
    fn eraser_index(&self) -> usize {
        self.brushes.iter().position(|b| b.kind == ToolKind::Eraser).unwrap_or(self.brush)
    }

    /// Перо или ластик выделения.
    fn sel_tool(&self) -> bool {
        matches!(self.kind(), ToolKind::SelPen | ToolKind::SelErs | ToolKind::BinSelPen | ToolKind::BinSelErs)
    }

    /// Ластик выделения (обычный или двоичный).
    fn sel_eraser(&self) -> bool {
        matches!(self.kind(), ToolKind::SelErs | ToolKind::BinSelErs)
    }

    fn grain_for(&self, tool: usize) -> Option<paint_core::stroke::Grain> {
        let paper = self.doc.layer(&self.selected).and_then(|l| l.paper.as_ref()).and_then(|p| Some((p.texture.clone()?, p.scale, p.rotation)));
        self.brushes[tool].stroke_grain(paper)
    }

    /// Кривые текущего слоя контура (разобранные, с кэшем по отпечатку данных).
    fn line_shapes(&mut self) -> Option<(u64, &[paint_formats::sai2_vector::Shape])> {
        let layer = self.doc.layer(&self.selected)?;
        let v = layer.vector.as_ref()?;
        let h = raw_hash(&v.raw);
        let fresh = self.line_view.as_ref().is_some_and(|(p, k, _)| *p == self.selected && *k == h);
        if !fresh {
            let shapes = paint_formats::sai2_vector::parse(&v.raw, &v.kind == b"liwk").ok()?;
            self.line_view = Some((self.selected.clone(), h, shapes));
        }
        self.line_view.as_ref().map(|(_, h, s)| (*h, s.as_slice()))
    }

    /// Узлы слоя контура поверх холста, как в SAI: кривые тонкой линией, узлы — точками (концы
    /// — жёлтыми ромбами), выделенные узлы — крупными кружками. Видны с «Правкой» и «Нажимом»
    /// или когда на слое выделены узлы.
    fn draw_line_nodes(&mut self, painter: &egui::Painter, xf: ViewXf) {
        let shap = self.doc.layer(&self.selected).and_then(|l| l.vector.as_ref()).is_some_and(|v| &v.kind == b"shap");
        let editing = if shap { self.shape_tool == ShapeTool::Edit } else { matches!(self.line_tool, LineTool::Edit | LineTool::Pressure) };
        let live = self.line_edit.as_ref().filter(|e| e.path == self.selected).map(|e| e.shapes.clone()).or_else(|| self.shape_node.as_ref().map(|(_, sh)| sh.clone()));
        let (hash, shapes) = match live {
            Some(sh) => (None, sh),
            None => match self.line_shapes() {
                Some((h, sh)) => (Some(h), sh.to_vec()),
                None => return,
            },
        };
        let sel: Vec<(usize, usize, usize)> = match &self.cp_sel {
            Some(c) if c.path == self.selected && (hash.is_none() || hash == Some(c.raw)) => c.nodes.iter().copied().collect(),
            _ => Vec::new(),
        };
        if !editing && sel.is_empty() {
            return;
        }
        let s = |p: [f64; 2]| xf.to_screen(Vec2::new(p[0] as f32, p[1] as f32));
        let curve = egui::Stroke::new(1.0_f32, Color32::from_rgb(220, 110, 210));
        for sh in &shapes {
            for p in &sh.paths {
                let o = p.offset;
                let at = |q: [f64; 2]| s([q[0] + o[0], q[1] + o[1]]);
                let n = p.points.len();
                let segs = if p.closed { n } else { n.saturating_sub(1) };
                for i in 0..segs {
                    let (a, b) = (&p.points[i], &p.points[(i + 1) % n]);
                    painter.add(egui::epaint::CubicBezierShape::from_points_stroke([at(a.point), at(a.handle_out), at(b.handle_in), at(b.point)], false, Color32::TRANSPARENT, curve));
                }
            }
        }
        let green = Color32::from_rgb(40, 200, 60);
        for (si, sh) in shapes.iter().enumerate() {
            for (pi, p) in sh.paths.iter().enumerate() {
                let n = p.points.len();
                for (ni, c) in p.points.iter().enumerate() {
                    let q = s([c.point[0] + p.offset[0], c.point[1] + p.offset[1]]);
                    if sel.contains(&(si, pi, ni)) {
                        painter.circle_filled(q, 4.5, green);
                        painter.circle_stroke(q, 4.5, egui::Stroke::new(1.0_f32, Color32::from_gray(40)));
                    } else if !p.closed && (ni == 0 || ni + 1 == n) {
                        let d = 3.5;
                        painter.add(egui::Shape::convex_polygon(vec![q + Vec2::new(0.0, -d), q + Vec2::new(d, 0.0), q + Vec2::new(0.0, d), q + Vec2::new(-d, 0.0)], Color32::from_rgb(250, 215, 0), egui::Stroke::NONE));
                    } else {
                        painter.circle_filled(q, 2.5, green);
                    }
                }
            }
        }
    }

    /// «Выделить узлы в выделении» (`whole` — «Выделить штрихи по выделению»: пути целиком,
    /// если выделение задевает их кривую) и «Снять выделение узлов» (`None`), как в SAI. Рамка
    /// выделения после выбора снимается — так делает SAI.
    fn select_cps(&mut self, whole: Option<bool>) {
        let Some(whole) = whole else {
            self.cp_sel = None;
            return;
        };
        let inside = |sel: &paint_core::selection::Selection, q: [f64; 2]| sel.amount(q[0].floor() as i32, q[1].floor() as i32) * 2 > paint_core::pixel::ONE;
        let sel_mask = self.doc.selection.clone();
        if sel_mask.is_empty() {
            self.status = String::from(tr("Нет выделения"));
            return;
        }
        let path = self.selected.clone();
        let Some((raw, shapes)) = self.line_shapes().map(|(h, s)| (h, s.to_vec())) else { return };
        let mut nodes = std::collections::BTreeSet::new();
        for (si, sh) in shapes.iter().enumerate() {
            for (pi, p) in sh.paths.iter().enumerate() {
                let o = p.offset;
                let abs = |q: [f64; 2]| [q[0] + o[0], q[1] + o[1]];
                let hit_cp: Vec<usize> = (0..p.points.len()).filter(|&ni| inside(&sel_mask, abs(p.points[ni].point))).collect();
                if !whole {
                    nodes.extend(hit_cp.into_iter().map(|ni| (si, pi, ni)));
                    continue;
                }
                // путь целиком, если выделения касается узел или точка кривой
                let n = p.points.len();
                let segs = if p.closed { n } else { n.saturating_sub(1) };
                let touched = !hit_cp.is_empty()
                    || (0..segs).any(|i| {
                        let (a, b) = (&p.points[i], &p.points[(i + 1) % n]);
                        let (p0, p1, p2, p3) = (abs(a.point), abs(a.handle_out), abs(b.handle_in), abs(b.point));
                        (1..32).any(|k| {
                            let t = k as f64 / 32.0;
                            let u = 1.0 - t;
                            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                            inside(&sel_mask, [w[0] * p0[0] + w[1] * p1[0] + w[2] * p2[0] + w[3] * p3[0], w[0] * p0[1] + w[1] * p1[1] + w[2] * p2[1] + w[3] * p3[1]])
                        })
                    });
                if touched {
                    nodes.extend((0..n).map(|ni| (si, pi, ni)));
                }
            }
        }
        self.status = trf("Выделено узлов: {0}", &[&nodes.len()]);
        self.cp_sel = Some(CpSelection { path, raw, nodes });
        self.deselect();
    }

    /// Рамка правящейся надписи и мигающий курсор (как в SAI).
    fn draw_text_box(&self, painter: &egui::Painter, xf: ViewXf) {
        let Some(e) = self.text_edit.as_ref() else { return };
        let carets = paint_formats::sai2_text::caret_positions(&self.text_now(e));
        let s = |p: [f64; 2]| xf.to_screen(Vec2::new(p[0] as f32, p[1] as f32));
        let pts: Vec<Pos2> = carets.iter().flat_map(|c| [s(c[0]), s(c[1])]).collect();
        let mut r = Rect::from_points(&pts).expand(4.0);
        if r.width() < 12.0 {
            r = r.expand2(Vec2::new(6.0, 0.0));
        }
        painter.rect_stroke(r, 0.0, egui::Stroke::new(1.0_f32, Color32::from_gray(150)));
        let t = painter.ctx().input(|i| i.time);
        if (t * 2.0) as i64 % 2 == 0 {
            if let Some(c) = carets.get(e.caret.min(carets.len() - 1)) {
                painter.line_segment([s(c[0]), s(c[1])], egui::Stroke::new(1.5_f32, Color32::from_rgb(220, 180, 0)));
            }
        }
        painter.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }

    /// Шрифт по умолчанию — первый из привычных, что есть в системе.
    fn ensure_text_font(&mut self) {
        if self.text_font.is_empty() {
            let fonts = paint_formats::sai2_text::system_fonts();
            self.text_font = ["Noto Sans", "DejaVu Sans", "Segoe UI", "Arial"]
                .iter()
                .find(|f| fonts.iter().any(|n| n == *f))
                .map(|f| f.to_string())
                .or_else(|| fonts.first().cloned())
                .unwrap_or_default();
        }
    }

    /// Щелчок инструментом «Текст», как в SAI: внутри рамки правящейся надписи — курсор туда;
    /// по выбранному текстовому слою — его правка; иначе сразу новый текстовый слой в этой точке.
    /// Набор идёт прямо на холсте, настройки — на панели инструмента.
    fn begin_text(&mut self, x: f64, y: f64) {
        use paint_formats::sai2_text;
        self.ensure_text_font();
        if let Some(i) = self.text_edit.as_ref().and_then(|e| text_hit(&self.text_now(e), x, y)) {
            if let Some(e) = self.text_edit.as_mut() {
                e.caret = i;
            }
            return;
        }
        self.finish_text(true);
        let existing = self
            .doc
            .layer(&self.selected)
            .and_then(|l| l.vector.as_ref())
            .filter(|v| &v.kind == b"text")
            .and_then(|v| sai2_text::parse(&v.raw))
            .filter(|t| text_hit(t, x, y).is_some());
        if let Some(t) = existing {
            let layer = self.doc.layer(&self.selected).unwrap();
            let orig = (layer.vector.clone(), layer.pixels.clone());
            if let Some(first) = t.runs.first() {
                self.text_font = first.font.clone();
                self.text_size = first.size;
                self.text_bold = first.style & sai2_text::STYLE_BOLD != 0;
                self.text_italic = first.style & sai2_text::STYLE_ITALIC != 0;
            }
            self.text_vertical = t.flags[0] & sai2_text::FLAG_VERTICAL != 0;
            let text = t.text();
            self.text_edit = Some(TextEditing { path: self.selected.clone(), x: t.x, y: t.y, caret: text.chars().count(), text, created: false, orig: Some(orig), base: Some(t), changed: false });
            return;
        }
        // новый слой «Текст» над текущим — сразу, как в SAI
        let mut path = self.selected.clone();
        let index = path.pop().map_or(0, |i| i + 1);
        path.push(index);
        let keys = self.doc.insert_layer_quiet(&path, Layer::new(tr("Текст")));
        self.selected = path.clone();
        self.after_structure_quiet(keys);
        self.text_edit = Some(TextEditing { path, x, y, text: String::new(), caret: 0, created: true, orig: None, base: None, changed: false });
        self.text_refresh();
    }

    /// Надпись, как она выглядит сейчас: текст правки и настройки панели.
    fn text_now(&self, e: &TextEditing) -> paint_formats::sai2_text::TextLayer {
        use paint_formats::sai2_text::{self, TextLayer, TextRun};
        let c = self.color();
        let style = if self.text_bold { sai2_text::STYLE_BOLD } else { 0 } | if self.text_italic { sai2_text::STYLE_ITALIC } else { 0 };
        let run = TextRun { font: self.text_font.clone(), size: self.text_size, color: [c.r(), c.g(), c.b()], style, text: e.text.clone() };
        let mut layer = e.base.clone().unwrap_or_else(|| TextLayer::new(e.x, e.y, run.clone()));
        let vflag = if self.text_vertical { sai2_text::FLAG_VERTICAL } else { 0 };
        // без изменений — слой как был (в том числе по отрезкам)
        let same = !e.changed
            && e.base.as_ref().is_some_and(|b| b.text() == e.text && b.flags[0] & sai2_text::FLAG_VERTICAL == vflag && b.runs.first().is_some_and(|r| r.font == run.font && r.size == run.size && r.style == style && r.color == run.color));
        if !same {
            layer.runs = vec![run];
            layer.flags[0] = (layer.flags[0] & !sai2_text::FLAG_VERTICAL) | vflag;
        }
        layer
    }

    /// Перерисовать правящуюся надпись на холсте (без записи в историю).
    fn text_refresh(&mut self) {
        use paint_formats::sai2_text;
        let Some(e) = self.text_edit.as_ref() else { return };
        let layer = self.text_now(e);
        let mut pixels = paint_core::tile::ColorMap::new();
        sai2_text::render(&layer, &mut pixels);
        let vector = paint_core::layer::VectorData { kind: *b"text", raw: sai2_text::to_bytes(&layer) };
        let path = e.path.clone();
        let keys = self.doc.set_vector_quiet(&path, Some(vector), pixels);
        self.invalidate(keys);
        self.thumbs.clear();
    }

    /// Что-то в надписи поменялось (текст или настройка панели) — перерисовать.
    fn text_changed(&mut self) {
        if let Some(e) = self.text_edit.as_mut() {
            e.changed = true;
        }
        self.text_refresh();
    }

    /// Закончить набор: живая правка снимается и записывается одним шагом отмены (`commit`),
    /// или надпись возвращается как была. Пустая новая надпись исчезает.
    fn finish_text(&mut self, commit: bool) {
        use paint_formats::sai2_text;
        let Some(e) = self.text_edit.take() else { return };
        // слой за время правки мог исчезнуть или смениться — тогда правка просто бросается
        let ours = self.doc.layer(&e.path).is_some_and(|l| l.vector.as_ref().is_some_and(|v| &v.kind == b"text") || (e.created && l.vector.is_none()));
        if !ours {
            return;
        }
        let layer = self.text_now(&e);
        let keep = commit && !e.text.is_empty() && (e.created || e.changed);
        if e.created {
            let (_, keys) = self.doc.remove_layer_quiet(&e.path);
            self.invalidate(keys);
        } else if let Some((v, px)) = e.orig.clone() {
            let keys = self.doc.set_vector_quiet(&e.path, v, px);
            self.invalidate(keys);
        }
        if keep {
            let mut pixels = paint_core::tile::ColorMap::new();
            sai2_text::render(&layer, &mut pixels);
            let vector = paint_core::layer::VectorData { kind: *b"text", raw: sai2_text::to_bytes(&layer) };
            if e.created {
                let mut l = Layer::new(tr("Текст"));
                l.vector = Some(vector);
                l.pixels = pixels;
                let keys = self.doc.insert_layer(&e.path, l);
                self.selected = e.path.clone();
                self.after_structure(keys);
            } else {
                let keys = self.doc.set_vector_layer(&e.path, vector, pixels);
                self.invalidate(keys);
            }
            self.dirty = true;
        } else if e.created {
            // пустая надпись: выбран снова слой под ней
            let mut p = e.path.clone();
            if let Some(last) = p.last_mut() {
                *last = last.saturating_sub(1);
            }
            if self.doc.layer(&p).is_some() {
                self.selected = p;
            }
            self.after_structure_quiet(Vec::new());
        }
        self.text_font = layer.runs.first().map_or(self.text_font.clone(), |r| r.font.clone());
        self.thumbs.clear();
    }

    /// Клавиши при наборе: буквы и вставка — в текст, стрелки, Home/End, Backspace/Delete,
    /// Enter — новая строка, Esc — закончить.
    fn text_keys(&mut self, ctx: &egui::Context) {
        let Some(e) = self.text_edit.as_mut() else { return };
        let events = ctx.input(|i| i.events.clone());
        let mut changed = false;
        let mut done = false;
        let byte = |t: &str, c: usize| t.char_indices().nth(c).map_or(t.len(), |(b, _)| b);
        for ev in events {
            match ev {
                egui::Event::Text(t) | egui::Event::Paste(t) => {
                    let t: String = t.chars().filter(|c| !c.is_control() || *c == '\n').collect();
                    if !t.is_empty() {
                        let at = byte(&e.text, e.caret);
                        e.text.insert_str(at, &t);
                        e.caret += t.chars().count();
                        changed = true;
                    }
                }
                egui::Event::Key { key, pressed: true, modifiers, .. } => {
                    let n = e.text.chars().count();
                    let lines: Vec<&str> = e.text.split('\n').collect();
                    // строка и место в ней
                    let (mut row, mut col, mut left) = (0, 0, e.caret);
                    for (r, l) in lines.iter().enumerate() {
                        let len = l.chars().count();
                        if left <= len {
                            (row, col) = (r, left);
                            break;
                        }
                        left -= len + 1;
                    }
                    let start_of = |r: usize| lines[..r].iter().map(|l| l.chars().count() + 1).sum::<usize>();
                    match key {
                        egui::Key::Escape => done = true,
                        egui::Key::Enter => {
                            let at = byte(&e.text, e.caret);
                            e.text.insert(at, '\n');
                            e.caret += 1;
                            changed = true;
                        }
                        egui::Key::Backspace if e.caret > 0 => {
                            let at = byte(&e.text, e.caret - 1);
                            e.text.remove(at);
                            e.caret -= 1;
                            changed = true;
                        }
                        egui::Key::Delete if e.caret < n => {
                            let at = byte(&e.text, e.caret);
                            e.text.remove(at);
                            changed = true;
                        }
                        egui::Key::ArrowLeft => e.caret = e.caret.saturating_sub(1),
                        egui::Key::ArrowRight => e.caret = (e.caret + 1).min(n),
                        egui::Key::Home if modifiers.command => e.caret = 0,
                        egui::Key::End if modifiers.command => e.caret = n,
                        egui::Key::Home => e.caret = start_of(row),
                        egui::Key::End => e.caret = start_of(row) + lines[row].chars().count(),
                        egui::Key::ArrowUp if row > 0 => e.caret = start_of(row - 1) + col.min(lines[row - 1].chars().count()),
                        egui::Key::ArrowDown if row + 1 < lines.len() => e.caret = start_of(row + 1) + col.min(lines[row + 1].chars().count()),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if changed {
            self.text_changed();
        }
        if done {
            self.finish_text(true);
        }
    }

    /// Настройки текста на панели инструмента (как в SAI): вертикально, цвет, размер, начертание,
    /// список шрифтов. Меняют правящуюся надпись сразу.
    fn text_panel(&mut self, ui: &mut egui::Ui, lw: f32, w: f32) {
        use paint_formats::sai2_text;
        self.ensure_text_font();
        let mut ch = false;
        sai_ui::row(ui, tr("Раскладка"), lw, true, |ui| {
            ch |= ui.checkbox(&mut self.text_vertical, tr("Вертикально")).changed();
        });
        let c = self.color();
        sai_ui::row(ui, tr("Цвет"), lw, true, |ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(32.0, 18.0), egui::Sense::hover());
            ui.painter().rect_filled(r, 0.0, c);
            ui.painter().rect_stroke(r, 0.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
        });
        sai_ui::row(ui, tr("Размер"), lw, true, |ui| {
            ch |= ui.add(egui::DragValue::new(&mut self.text_size).range(1.0..=999.0).speed(0.5).suffix(" px")).changed();
        });
        sai_ui::row(ui, tr("Начертание"), lw, true, |ui| {
            ch |= ui.checkbox(&mut self.text_bold, tr("Жирный")).changed();
            ch |= ui.checkbox(&mut self.text_italic, tr("Курсив")).changed();
        });
        sai_ui::row(ui, tr("Шрифт"), lw, true, |ui| {
            ui.add(egui::TextEdit::singleline(&mut self.font_filter).hint_text(tr("Поиск")).desired_width(ui.available_width() - 4.0));
        });
        let fonts = sai2_text::system_fonts();
        let f = self.font_filter.to_lowercase();
        // список, как у SAI: белый, имена в строку (длинные обрезаются)
        egui::Frame::none().stroke(egui::Stroke::new(1.0_f32, sai_ui::border())).fill(sai_ui::gray(255)).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("font_list").max_height(240.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.set_width(w - 4.0);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                ui.spacing_mut().item_spacing.y = 0.0;
                for name in fonts.iter().filter(|n| f.is_empty() || n.to_lowercase().contains(&f)) {
                    let sel = *name == self.text_font;
                    let r = ui.add(egui::SelectableLabel::new(sel, egui::RichText::new(name).size(13.0))).on_hover_text(name);
                    if sel && self.font_scroll {
                        r.scroll_to_me(Some(egui::Align::Center));
                        self.font_scroll = false;
                    }
                    if r.clicked() && !sel {
                        self.text_font = name.clone();
                        ch = true;
                    }
                }
            });
        });
        // цвет надписи — основной цвет: сменили на круге — надпись тоже
        let col = [c.r(), c.g(), c.b()];
        if self.text_edit.is_some() && self.text_edit.as_ref().map(|e| self.text_now(e).runs.first().map(|r| r.color)) != Some(Some(col)) {
            ch = true;
        }
        if ch && self.text_edit.is_some() {
            self.text_changed();
        }
    }

    /// Окно «Обновление»: что нашлось, заметки выпуска, загрузка и перезапуск.
    fn update_window(&mut self, ctx: &egui::Context) {
        use update::State;
        let state = self.update.lock().unwrap().clone();
        let mut open = true;
        let mut close = false;
        crate::sai_ui::dialog(tr("Обновление"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.label(trf("Установлена версия {0}.", &[&update::current()]));
                let release = match &state {
                    State::Available(r) | State::Downloading(r) | State::Installed(r) => Some(r.clone()),
                    State::Failed(_, r) => r.clone(),
                    _ => None,
                };
                match &state {
                    State::Idle | State::Checking => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(tr("Проверка…"));
                        });
                    }
                    State::UpToDate => {
                        ui.label(tr("Это последняя версия."));
                    }
                    State::Failed(err, _) => {
                        ui.colored_label(sai_ui::header(), tr("Не получилось:"));
                        ui.add(egui::Label::new(egui::RichText::new(err).weak()).wrap());
                    }
                    _ => {}
                }
                if let Some(r) = &release {
                    ui.strong(trf("Новая версия: {0}", &[&r.version]));
                    let notes = update::notes_for(&r.notes, i18n::code());
                    if !notes.is_empty() {
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            ui.add(egui::Label::new(notes.replace("**", "")).wrap());
                        });
                    }
                    ui.add_space(4.0);
                    match &state {
                        State::Downloading(_) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(tr("Загрузка и установка…"));
                            });
                        }
                        State::Installed(_) => {
                            ui.label(tr("Готово: новая версия откроется при следующем запуске."));
                            ui.horizontal(|ui| {
                                let restart = ui
                                    .add_enabled(!self.dirty, egui::Button::new(tr("Перезапустить сейчас")))
                                    .on_disabled_hover_text(tr("Сначала сохраните холст"));
                                if restart.clicked() && update::restart() {
                                    self.quit_requested = true;
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                                if ui.button(tr("Позже")).clicked() {
                                    close = true;
                                }
                            });
                        }
                        _ => {
                            ui.horizontal(|ui| {
                                if r.asset.is_some() && ui.button(tr("Скачать и установить")).clicked() {
                                    update::install(&self.update, r.clone(), ctx);
                                }
                                if ui.button(tr("Страница выпуска")).clicked() {
                                    update::open_url(&r.page);
                                }
                                if ui.button(tr("Позже")).clicked() {
                                    close = true;
                                }
                            });
                        }
                    }
                } else if ui.button(tr("Страница выпусков")).clicked() {
                    update::open_url(&format!("{}/releases", update::REPO));
                }
            });
        self.show_update = open && !close;
    }

    /// Образец мазка текущей кисти над её настройками (как в SAI 2018+): пересчитывается, когда
    /// меняются настройки.
    fn brush_preview_ui(&mut self, ui: &mut egui::Ui, width: f32) {
        let b = &self.brushes[self.brush].brush;
        let mut kv = paint_brush::Kv::default();
        paint_brush::write(b, &mut kv, "");
        let key = format!("{}{}", b.kind.key(), kv.to_text());
        let (w, h) = ((width.max(80.0) * self.ppp) as u32, (40.0 * self.ppp) as u32);
        let key = format!("{key}{w}");
        if self.brush_preview.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut pb = b.clone();
            // ластик, смешивание и сдвиг краски на пустом образце не видны — рисуются как кисть
            pb.params.erase = false;
            pb.params.mix = None;
            // мазок на шашке прозрачности, как в SAI 2
            let layer = pb.preview_layer_rgba(w, h);
            let cell = (6.0 * self.ppp).max(4.0) as u32;
            let mut rgba = Vec::with_capacity(layer.len());
            for (i, p) in layer.as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = (i as u32 % w, i as u32 / w);
                let bg = if (x / cell + y / cell).is_multiple_of(2) { 255u32 } else { 228 };
                let a = p[3] as u32;
                rgba.extend((0..3).map(|c| ((p[c] as u32 * a + bg * (255 - a)) / 255) as u8));
                rgba.push(255);
            }
            let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            let tex = ui.ctx().load_texture("brush_preview", img, egui::TextureOptions::LINEAR);
            self.brush_preview = Some((key, tex));
        }
        if let Some((_, tex)) = &self.brush_preview {
            ui.add(egui::Image::new((tex.id(), Vec2::new(w as f32 / self.ppp, h as f32 / self.ppp))));
        }
    }

    /// Цвет мазка и случайности кисти-разброса: своё зерно у каждого мазка; цвет — с разбросом
    /// на весь мазок или (флажок «К каждой форме») свой у каждой формы.
    fn stroke_color(&self, stroke: &mut Stroke) -> [u8; 3] {
        let c = self.color();
        let fg = [c.r(), c.g(), c.b()];
        let bg = [self.back.r(), self.back.g(), self.back.b()];
        // цвет мазка нужен и цветному отпечатку: его не цветные картинки набора кладут его
        stroke.shape_colors = Some((fg, bg));
        let Some(sc) = stroke.params.scatter else { return fg };
        stroke.seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        if sc.each_shape {
            fg
        } else {
            let c = sc.color(fg, bg, stroke.seed);
            stroke.shape_colors = Some((c, bg));
            c
        }
    }

    /// Сделать текущим набор образцов `k` (цвета прежнего набора запоминаются).
    fn switch_swatch_set(&mut self, k: usize) {
        if k >= self.swatch_sets.len() {
            return;
        }
        self.swatch_sets[self.swatch_set].1 = self.swatches.clone();
        self.swatch_set = k;
        self.swatches = self.swatch_sets[k].1.clone();
        self.swatches.resize(SWATCHES, None);
        self.save_settings();
    }

    /// Окно «Менеджер ресурсов» (SAI 2020+): наборы образцов, бумаги, формы и текстуры кисти,
    /// отпечатки, черновики; группы; новый ресурс из слоя.
    fn assets_window(&mut self, ctx: &egui::Context) {
        let Some(mut w) = self.assets.take() else { return };
        let mut open = true;
        let mut status: Option<String> = None;
        crate::sai_ui::dialog(tr("Менеджер ресурсов")).open(&mut open).resizable(true).default_width(560.0).show(ctx, |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(170.0);
                    if ui.selectable_label(w.kind.is_none(), tr("Наборы образцов")).clicked() {
                        w = AssetsWindow::default();
                    }
                    for k in assets::Kind::ALL {
                        if ui.selectable_label(w.kind == Some(k), tr(k.label())).clicked() {
                            w = AssetsWindow { kind: Some(k), ..Default::default() };
                        }
                    }
                });
                ui.separator();
                ui.vertical(|ui| {
                    match w.kind {
                        None => self.swatch_sets_ui(ui, &mut w),
                        Some(k) => {
                            if let Some(s) = self.asset_files_ui(ui, &mut w, k) {
                                status = Some(s);
                            }
                        }
                    }
                });
            });
        });
        if let Some(s) = status {
            self.status = s;
        }
        if open {
            self.assets = Some(w);
        }
    }

    /// Наборы образцов в менеджере ресурсов.
    fn swatch_sets_ui(&mut self, ui: &mut egui::Ui, w: &mut AssetsWindow) {
        let mut pick = None;
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            for (k, (name, cols)) in self.swatch_sets.iter().enumerate() {
                let n = if k == self.swatch_set { self.swatches.iter().flatten().count() } else { cols.iter().flatten().count() };
                let label = format!("{}{name} ({n})", if k == self.swatch_set { "● " } else { "" });
                if ui.selectable_label(w.sel.as_deref() == Some(&k.to_string()), label).clicked() {
                    w.sel = Some(k.to_string());
                    w.name = name.clone();
                }
                let _ = &mut pick;
            }
        });
        ui.horizontal(|ui| {
            if ui.button(tr("Новый набор")).clicked() {
                self.swatch_sets.push((trf("Набор {0}", &[&(self.swatch_sets.len() + 1)]), vec![None; SWATCHES]));
                pick = Some(self.swatch_sets.len() - 1);
            }
            let sel = w.sel.as_deref().and_then(|v| v.parse::<usize>().ok()).filter(|&k| k < self.swatch_sets.len());
            if let Some(k) = sel {
                if ui.button(tr("Сделать текущим")).clicked() {
                    pick = Some(k);
                }
                if ui.add_enabled(self.swatch_sets.len() > 1, egui::Button::new(tr("Удалить"))).clicked() {
                    if k == self.swatch_set {
                        self.swatch_set = 0;
                    } else if k < self.swatch_set {
                        self.swatch_set -= 1;
                    }
                    let cur = if k == self.swatch_set && k == 0 { 1 } else { self.swatch_set };
                    self.swatch_sets.remove(k);
                    self.swatch_set = cur.min(self.swatch_sets.len() - 1);
                    self.swatches = self.swatch_sets[self.swatch_set].1.clone();
                    self.swatches.resize(SWATCHES, None);
                    w.sel = None;
                    self.save_settings();
                }
            }
        });
        if let Some(k) = w.sel.as_deref().and_then(|v| v.parse::<usize>().ok()).filter(|&k| k < self.swatch_sets.len()) {
            ui.horizontal(|ui| {
                ui.label(tr("Название:"));
                ui.add(egui::TextEdit::singleline(&mut w.name).desired_width(200.0));
                if ui.button(tr("Переименовать")).clicked() && !w.name.trim().is_empty() {
                    self.swatch_sets[k].0 = w.name.trim().to_string();
                    self.save_settings();
                }
            });
        }
        if let Some(k) = pick {
            self.switch_swatch_set(k);
            w.sel = Some(k.to_string());
        }
    }

    /// Ресурсы-файлы вида `k` в менеджере ресурсов; возвращает сообщение для строки состояния.
    fn asset_files_ui(&mut self, ui: &mut egui::Ui, w: &mut AssetsWindow, k: assets::Kind) -> Option<String> {
        let mut msg = None;
        let items = k.items();
        let group_of = |n: &str| self.asset_groups.get(&format!("{}/{n}", k.dir())).cloned().unwrap_or_default();
        let mut groups: Vec<String> = items.iter().map(|n| group_of(n)).collect();
        groups.sort();
        groups.dedup();
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            if items.is_empty() {
                ui.weak(tr("Своих ресурсов этого вида пока нет"));
            }
            for g in &groups {
                ui.strong(if g.is_empty() { tr("[ Без группы ]").to_string() } else { g.clone() });
                for n in items.iter().filter(|n| group_of(n) == *g) {
                    if ui.selectable_label(w.sel.as_deref() == Some(n.as_str()), format!("   {n}")).clicked() {
                        w.sel = Some(n.clone());
                        w.name = n.clone();
                        w.group = g.clone();
                        w.confirm_delete = false;
                    }
                }
            }
        });
        if let Some(sel) = w.sel.clone().filter(|n| items.contains(n)) {
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(tr("Название:"));
                ui.add(egui::TextEdit::singleline(&mut w.name).desired_width(200.0));
                if ui.button(tr("Переименовать")).clicked() {
                    match assets::rename(k, &sel, &w.name) {
                        Ok(n) => {
                            if let Some(g) = self.asset_groups.remove(&format!("{}/{sel}", k.dir())) {
                                self.asset_groups.insert(format!("{}/{n}", k.dir()), g);
                            }
                            w.sel = Some(n);
                            self.grain_names = None;
                            self.save_settings();
                        }
                        Err(e) => msg = Some(e),
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label(tr("Группа:"));
                ui.add(egui::TextEdit::singleline(&mut w.group).desired_width(200.0));
                if ui.button(tr("Перенести")).clicked() {
                    let key = format!("{}/{sel}", k.dir());
                    if w.group.trim().is_empty() {
                        self.asset_groups.remove(&key);
                    } else {
                        self.asset_groups.insert(key, w.group.trim().to_string());
                    }
                    self.save_settings();
                }
            });
            ui.horizontal(|ui| {
                if k == assets::Kind::Scratch && ui.button(tr("Открыть в черновике")).clicked() {
                    msg = Some(self.load_scratch(&sel));
                }
                if !w.confirm_delete {
                    if ui.button(tr("Удалить…")).clicked() {
                        w.confirm_delete = true;
                    }
                } else {
                    ui.colored_label(Color32::from_rgb(190, 50, 30), trf("Удалить «{0}» с диска?", &[&sel]));
                    if ui.button(tr("Да")).clicked() {
                        msg = Some(match assets::delete(k, &sel) {
                            Ok(()) => trf("«{0}» удалён", &[&sel]),
                            Err(e) => e,
                        });
                        self.asset_groups.remove(&format!("{}/{sel}", k.dir()));
                        w.sel = None;
                        w.confirm_delete = false;
                        self.grain_names = None;
                        self.save_settings();
                    }
                    if ui.button(tr("Нет")).clicked() {
                        w.confirm_delete = false;
                    }
                }
            });
        }
        ui.separator();
        // новый ресурс: черновик — из черновика, остальное — из текущего слоя
        if k == assets::Kind::Scratch {
            ui.horizontal(|ui| {
                ui.label(tr("Название:"));
                ui.add(egui::TextEdit::singleline(&mut w.name).desired_width(200.0));
                if ui.button(tr("Сохранить текущий черновик")).clicked() {
                    let d = &self.scratch.doc;
                    msg = Some(match assets::create(k, &w.name, d.width as usize, d.height as usize, &d.flatten(), assets::ImageType::Alpha) {
                        Ok(n) => trf("Черновик сохранён: «{0}»", &[&n]),
                        Err(e) => e,
                    });
                }
            });
            return msg;
        }
        ui.label(tr("Новый из текущего слоя (выделенная часть или всё нарисованное):"));
        ui.horizontal(|ui| {
            use assets::ImageType as T;
            let mut cur = w.image.unwrap_or(T::BlackOnWhite);
            if cur == T::Argb && k != assets::Kind::Tip {
                cur = T::BlackOnWhite;
            }
            for (t, name) in [(T::BlackOnWhite, tr("Чёрное на белом")), (T::WhiteOnBlack, tr("Белое на чёрном")), (T::Alpha, tr("По прозрачности")), (T::Argb, tr("В цвете (ARGB)"))] {
                // в цвете — только отпечатки и формы россыпи; бумага, формы и текстуры — серые
                if t == T::Argb && k != assets::Kind::Tip {
                    continue;
                }
                let mut r = ui.radio(cur == t, name);
                if t == T::Argb {
                    r = r.on_hover_text(tr("Отпечаток кладёт свои цвета, а не основной цвет"));
                }
                if r.clicked() {
                    w.image = Some(t);
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label(tr("Название:"));
            ui.add(egui::TextEdit::singleline(&mut w.name).desired_width(200.0));
            if ui.button(tr("Создать")).clicked() {
                msg = Some(match self.layer_rgba() {
                    Some((lw, lh, rgba)) => match assets::create(k, &w.name, lw, lh, &rgba, w.image.filter(|&t| t != assets::ImageType::Argb || k == assets::Kind::Tip).unwrap_or(assets::ImageType::BlackOnWhite)) {
                        Ok(n) => {
                            self.grain_names = None;
                            w.sel = Some(n.clone());
                            trf("Ресурс создан: «{0}»", &[&n])
                        }
                        Err(e) => e,
                    },
                    None => tr("На слое нечего взять").to_string(),
                });
            }
        });
        msg
    }

    /// Пиксели текущего слоя (8 бит, без предумножения) в границах выделения или нарисованного.
    fn layer_rgba(&self) -> Option<(usize, usize, Vec<u8>)> {
        let layer = self.doc.layer(&self.selected)?;
        let sel = &self.doc.selection;
        let (x0, y0, x1, y1) = if sel.mask.tiles.is_empty() { paint_core::selection::content_bounds(&layer.pixels)? } else { sel.bounds()? };
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            return None;
        }
        let mut out = Vec::with_capacity(w * h * 4);
        for y in y0..y1 {
            for x in x0..x1 {
                let mut p = paint_core::pixel::to_rgba8(layer.pixels.get(x, y));
                if !sel.mask.tiles.is_empty() {
                    p[3] = ((p[3] as u32 * sel.amount(x, y)) / paint_core::pixel::ONE) as u8;
                }
                out.extend_from_slice(&p);
            }
        }
        Some((w, h, out))
    }

    /// Открыть сохранённый черновик (вписать в размер черновика).
    fn load_scratch(&mut self, name: &str) -> String {
        let Some(p) = assets::Kind::Scratch.path(name) else { return tr("нет папки настроек").to_string() };
        match paint_core::io::load_image(&p) {
            Ok((iw, ih, rgba)) => {
                let d = &mut self.scratch.doc;
                d.layers[0].pixels = paint_core::tile::ColorMap::new();
                for y in 0..ih.min(d.height) {
                    for x in 0..iw.min(d.width) {
                        let i = ((y * iw + x) * 4) as usize;
                        let c = [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]];
                        d.layers[0].pixels.set(x as i32, y as i32, paint_core::pixel::from_rgba8(c));
                    }
                }
                self.scratch.dirty = true;
                trf("Черновик «{0}» открыт", &[&name])
            }
            Err(e) => e.to_string(),
        }
    }

    /// Поменять основной и фоновый цвет (X, стрелка у квадратов цвета).
    fn swap_colors(&mut self) {
        let fore = self.color();
        self.hsv = sai_ui::rgb_to_hsv(self.back);
        self.back = fore;
    }

    /// Основной цвет из RGB; у серого тон не определён — прежний остаётся.
    /// Оси симметрии — по середине холста.
    fn mirror(&self) -> paint_core::Mirror {
        let (cx, cy) = (self.doc.width as f32 / 2.0, self.doc.height as f32 / 2.0);
        let radial = (self.symmetry == 4).then(|| {
            let [x, y] = self.sym_center.unwrap_or([cx, cy]);
            paint_core::Radial { cx: x, cy: y, angle: self.sym_angle.to_radians(), n: self.sym_n, mirror: self.sym_mirror }
        });
        paint_core::Mirror {
            radial,
            x: (self.symmetry < 4 && self.symmetry & 1 != 0).then_some(cx),
            y: (self.symmetry < 4 && self.symmetry & 2 != 0).then_some(cy),
            wrap: self.wrap_around.then_some((self.doc.width as f32, self.doc.height as f32)),
        }
    }

    /// Цвет мазка — в начало недавних (без повторов).
    fn push_recent(&mut self, c: Color32) {
        self.recent_colors.retain(|&x| x != c);
        self.recent_colors.insert(0, c);
        self.recent_colors.truncate(RECENT_COLORS);
        // Как в SAI: использованный цвет сам ложится в первую пустую клетку образцов
        // (занятые клетки не трогаются).
        if !self.swatches.contains(&Some(c)) {
            if let Some(slot) = self.swatches.iter_mut().find(|s| s.is_none()) {
                *slot = Some(c);
            }
        }
    }

    /// Кисти Clip Studio Paint — новыми инструментами в конец сетки (docs/33-csp-brushes.md).
    /// Текстура кисти пишется в свою папку программы `brushtex` как BMP.
    fn import_csp(&mut self, path: &std::path::Path) {
        match paint_formats::csp::load(path) {
            Ok(b) => self.add_imported(&b, "CSP"),
            Err(e) => self.status = trf("Кисть CSP не открылась: {0}", &[&e]),
        }
    }

    /// Спросить, куда сохранить кисть `i` (или весь набор при `None`).
    fn ask_save_brush(&mut self, i: Option<usize>) {
        let p = self.brush_default_path(i);
        let ask = i.map_or(files::Ask::SaveBrushSet, files::Ask::SaveBrush);
        if !self.native_dialog(ask, &p) {
            self.save_brush_file(p, i);
        }
    }

    /// Куда сохранять кисти без окна выбора: папка настроек, `brushes/`.
    fn brush_default_path(&self, i: Option<usize>) -> PathBuf {
        let dir = settings::dir().unwrap_or_else(|| std::env::current_dir().unwrap_or_default()).join("brushes");
        let _ = std::fs::create_dir_all(&dir);
        match i {
            Some(i) => dir.join(format!("{}.gsbrush", paint_brush::safe_name(&self.brushes[i].full_name()))),
            None => dir.join(format!("{}.gsbrushes", tr("Мои кисти"))),
        }
    }

    /// Динамика инструмента `i` в мазок: связи и (если выбрана) своя динамика из плагина.
    fn attach_dynamics(&mut self, st: &mut Stroke, i: usize) {
        st.dynamics = self.brushes[i].dynamics.clone();
        let Some(spec) = self.brushes[i].dyn_plugin.clone() else { return };
        let Some((id, name)) = spec.split_once('/') else { return };
        match self.plugins.iter().find(|p| p.plugin.id == id) {
            Some(p) => match paint_plugin::dynamics_hook(&p.plugin, name) {
                Ok((hook, err)) => {
                    st.dyn_hook = Some(hook);
                    self.dyn_error = Some(err);
                }
                Err(e) => self.status = trf("Ошибка плагина «{0}»: {1}", &[&p.plugin.name, &e]),
            },
            None => self.status = trf("Динамика «{0}»: плагин {1} не установлен", &[&name, &id]),
        }
    }

    /// Окно «Водяной знак»: текст или картинка, место, размер, непрозрачность; предпросмотр на
    /// уменьшенном рисунке.
    fn watermark_window(&mut self, ctx: &egui::Context) {
        use paint_formats::watermark::Place;
        let mut open = true;
        let mut changed = false;
        let mut pick_image = false;
        crate::sai_ui::dialog(tr("Водяной знак")).open(&mut open).resizable(false).show(ctx, |ui| {
            ui.spacing_mut().slider_width = 180.0;
            ui.checkbox(&mut self.watermark_on, tr("Добавлять при экспорте картинки и в запись процесса"));
            let wm = &mut self.watermark;
            ui.horizontal(|ui| {
                ui.label(tr("Текст"));
                changed |= ui.add_enabled(wm.image.is_none(), egui::TextEdit::singleline(&mut wm.text).desired_width(220.0)).changed();
            });
            ui.horizontal(|ui| {
                ui.label(tr("Картинка"));
                ui.label(wm.image.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tr("[ нет — текст ]").to_string()));
                if ui.small_button(tr("Выбрать…")).clicked() {
                    pick_image = true;
                }
                if wm.image.is_some() && ui.small_button("×").clicked() {
                    wm.image = None;
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(tr("Место"));
                let name = |p: Place| match p {
                    Place::BottomRight => tr("справа внизу"),
                    Place::BottomLeft => tr("слева внизу"),
                    Place::TopRight => tr("справа вверху"),
                    Place::TopLeft => tr("слева вверху"),
                    Place::Center => tr("посередине"),
                    Place::Tiled => tr("по всей картинке"),
                };
                egui::ComboBox::from_id_salt("wmplace").selected_text(name(wm.place)).show_ui(ui, |ui| {
                    for p in Place::ALL {
                        changed |= ui.selectable_value(&mut wm.place, p, name(p)).changed();
                    }
                });
            });
            changed |= ui.add(egui::Slider::new(&mut wm.size, 0.01..=0.3).custom_formatter(|v, _| format!("{:.0} %", v * 100.0)).text(tr("Размер"))).changed();
            changed |= ui.add(egui::Slider::new(&mut wm.opacity, 0.05..=1.0).custom_formatter(|v, _| format!("{:.0} %", v * 100.0)).text(tr("Непрозрачность"))).changed();
            changed |= ui.add(egui::Slider::new(&mut wm.margin, 0.0..=0.1).custom_formatter(|v, _| format!("{:.1} %", v * 100.0)).text(tr("Отступ"))).changed();
            if wm.image.is_none() {
                let mut c = Color32::from_rgb(wm.color[0], wm.color[1], wm.color[2]);
                ui.horizontal(|ui| {
                    ui.label(tr("Цвет"));
                    if ui.color_edit_button_srgba(&mut c).changed() {
                        wm.color = [c.r(), c.g(), c.b()];
                        changed = true;
                    }
                });
            }
            if (self.watermark_preview.is_none() || changed) && self.doc.fits_flat() {
                // предпросмотр: рисунок, уменьшенный до 360 px по большей стороне
                let (w, h) = (self.doc.width, self.doc.height);
                let k = (360.0 / w.max(h) as f32).min(1.0);
                let (pw, ph) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
                let full = self.doc.flatten();
                let mut img = vec![0u8; (pw * ph * 4) as usize];
                for y in 0..ph {
                    for x in 0..pw {
                        let (sx, sy) = ((x as f32 / k) as u32, (y as f32 / k) as u32);
                        let si = ((sy.min(h - 1) * w + sx.min(w - 1)) * 4) as usize;
                        img[((y * pw + x) * 4) as usize..][..4].copy_from_slice(&full[si..si + 4]);
                    }
                }
                paint_formats::watermark::apply(&mut img, pw, ph, wm);
                self.watermark_preview = Some(ctx.load_texture("wm_preview", egui::ColorImage::from_rgba_unmultiplied([pw as usize, ph as usize], &img), egui::TextureOptions::LINEAR));
            }
            if let Some(t) = &self.watermark_preview {
                ui.image((t.id(), t.size_vec2()));
            }
            ui.label(tr("Знак добавляется только в экспорт (PNG, JPEG, WebP и др.) и в запись процесса; в сам рисунок и в .sai2 он не пишется."));
        });
        if pick_image {
            let dir = self.file.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("x"));
            if !self.native_dialog(files::Ask::Watermark, &dir) {
                self.status = tr("Окно выбора файла недоступно; перетащите файл в окно").to_string();
            }
        }
        if !open {
            self.show_watermark = false;
            self.save_settings();
        }
    }

    /// Перечитать установленные плагины.
    fn reload_plugins(&mut self) {
        let (list, errors) = plugins::load_all();
        self.plugins = list;
        self.plugin_errors = errors;
    }

    /// Содержимое меню «Фильтр»: выпадающий список кнопки в правом верхнем углу.
    fn filters_menu(&mut self, ui: &mut egui::Ui) {
        for (item, key, kind) in [("Тон и насыщенность…", "Ctrl+U", FilterKind::HueSaturation), ("Яркость и контраст…", "", FilterKind::BrightnessContrast), ("Уровни…", "", FilterKind::Levels), ("Кривые…", "", FilterKind::Curves), ("Заменить цвет…", "", FilterKind::ReplaceColor)] {
            if ui.add(menu_item(item, key)).clicked() {
                self.open_filter(kind);
                ui.close_menu();
            }
        }
        // подменю — как в Clip Studio Paint
        ui.menu_button(menu_icons::label("Размытие"), |ui| {
            for (item, kind) in [
                ("Среднее", FilterKind::Average),
                ("Размытие", FilterKind::Blur),
                ("Сильное размытие", FilterKind::BlurStrong),
                ("Размытие по Гауссу…", FilterKind::GaussianBlur),
                ("Размытие линзы…", FilterKind::Lens),
                ("Размытие в движении…", FilterKind::Motion),
                ("Радиальное размытие…", FilterKind::Radial),
                ("Размытие вращением…", FilterKind::Spin),
                ("Сглаживание краёв", FilterKind::Smoothing),
            ] {
                if ui.add(menu_icons::button(item)).clicked() {
                    self.open_filter(kind);
                    ui.close_menu();
                }
            }
        });
        ui.menu_button(menu_icons::label("Эффекты"), |ui| {
            for (item, kind) in [
                ("Дисперсия…", FilterKind::Aberration),
                ("Шум…", FilterKind::Noise),
                ("Мозаика…", FilterKind::Mosaic),
                ("Кристаллизация…", FilterKind::Crystallize),
                ("Ретро-плёнка…", FilterKind::RetroFilm),
                ("Карандашный рисунок…", FilterKind::Pencil),
                ("Художественный…", FilterKind::Artistic),
            ] {
                if ui.add(menu_icons::button(item)).clicked() {
                    self.open_filter(kind);
                    ui.close_menu();
                }
            }
        });
        ui.menu_button(menu_icons::label("Искажение"), |ui| {
            use paint_core::filters::DistortKind as D;
            for (item, kind) in [
                ("Щипок…", D::Pinch),
                ("Рябь…", D::Ripple),
                ("Рыбий глаз…", D::Fisheye),
                ("Полярные координаты…", D::Polar),
                ("Волна…", D::Wave),
                ("Скручивание…", D::Twirl),
            ] {
                if ui.add(menu_icons::button(item)).clicked() {
                    self.open_filter(FilterKind::Distort(kind));
                    ui.close_menu();
                }
            }
        });
        ui.menu_button(menu_icons::label("Отрисовка"), |ui| {
            if ui.add(menu_icons::button("Шум Перлина…")).clicked() {
                self.open_filter(FilterKind::Perlin);
                ui.close_menu();
            }
        });
        ui.menu_button(menu_icons::label("Коррекция"), |ui| {
            for (item, kind) in [("Удаление пыли…", FilterKind::Dust), ("Изменение толщины линий…", FilterKind::LineWidth), ("Медиана…", FilterKind::Median)] {
                if ui.add(menu_icons::button(item)).clicked() {
                    self.open_filter(kind);
                    ui.close_menu();
                }
            }
        });
        ui.menu_button(menu_icons::label("Резкость"), |ui| {
            for (item, kind) in [("Резкость", FilterKind::Sharpen), ("Сильная резкость", FilterKind::SharpenMore), ("Нерезкая маска…", FilterKind::Unsharp)] {
                if ui.add(menu_icons::button(item)).clicked() {
                    self.open_filter(kind);
                    ui.close_menu();
                }
            }
        });
    }

    /// Содержимое меню «Вид» (перенесено в «Окно», чтобы не занимать строку меню).
    fn view_menu(&mut self, ui: &mut egui::Ui) {
        if ui.add(menu_item("Увеличить", "Ctrl++")).clicked() {
            self.set_zoom(self.zoom * 1.25);
            ui.close_menu();
        }
        if ui.add(menu_item("Уменьшить", "Ctrl+−")).clicked() {
            self.set_zoom(self.zoom / 1.25);
            ui.close_menu();
        }
        if ui.add(menu_item("Масштаб 100%", "Ctrl+Alt+0")).clicked() {
            self.set_zoom(1.0 / self.ppp);
            ui.close_menu();
        }
        if ui.add(menu_icons::button("Вписать в окно")).clicked() {
            self.fit_pending = true;
            ui.close_menu();
        }
        if ui.checkbox(&mut self.pixel_grid, tr("Пиксельная сетка (от 800 %)")).clicked() {
            ui.close_menu();
        }
        if ui.checkbox(&mut self.wrap_around, tr("Бесшовный режим (холст повторяется)")).clicked() {
            ui.close_menu();
        }
        ui.separator();
        if ui.add(menu_item("Повернуть вид против часовой", "Shift+PageUp")).clicked() {
            self.rotate_view(-15.0);
            ui.close_menu();
        }
        if ui.add(menu_item("Повернуть вид по часовой", "Shift+PageDown")).clicked() {
            self.rotate_view(15.0);
            ui.close_menu();
        }
        if ui.add(menu_item("Сбросить положение вида", "Home")).clicked() {
            self.reset_view_position();
            ui.close_menu();
        }
        if ui.add(menu_item("Сбросить угол вида", "Shift+Home")).clicked() {
            self.rotate_view(0.0);
            ui.close_menu();
        }
        if ui.add(egui::Button::image_and_text(icons::image(ui.ctx(), "view_tab"), tr("Новый вид"))).clicked() {
            self.new_view();
            ui.close_menu();
        }
        if ui.add(egui::Button::image_and_text(icons::image(ui.ctx(), "view_float"), tr("Новый плавающий вид"))).clicked() {
            self.float_view = Some(FloatView { zoom: self.zoom, offset: self.offset, angle: self.view_angle, flip: self.view_flip });
            ui.close_menu();
        }
        let many = self.views.len() > 1;
        if ui.add_enabled(many, menu_icons::button("Предыдущий вид")).clicked() {
            self.switch_view((self.active_view + self.views.len() - 1) % self.views.len());
            ui.close_menu();
        }
        if ui.add_enabled(many, menu_icons::button("Следующий вид")).clicked() {
            self.switch_view((self.active_view + 1) % self.views.len());
            ui.close_menu();
        }
        if ui.add_enabled(many, menu_icons::button("Закрыть все виды")).clicked() {
            self.close_all_views();
            ui.close_menu();
        }
        ui.separator();
        let mut flip = self.view_flip;
        if ui.checkbox(&mut flip, tr("Зеркало вида")).on_hover_text("H").clicked() {
            self.view_flip = flip;
            ui.close_menu();
        }
        // открытые холсты внизу меню, как в SAI: «1 Имя (масштаб)»
        ui.separator();
        let names: Vec<String> = (0..self.tabs.len())
            .map(|i| match self.tabs.get(i) {
                Some(Some(t)) => format!("{} {} ({:.0}%)", i + 1, t.title(), t.zoom * self.ppp * 100.0),
                _ => format!("{} {} ({:.0}%)", i + 1, self.file_name(), self.zoom * self.ppp * 100.0),
            })
            .collect();
        for (i, n) in names.iter().enumerate() {
            if ui.radio(i == self.active_tab, n).clicked() {
                self.switch_tab(i);
                ui.close_menu();
            }
        }
    }


    /// Меню «Плагины»: команды (подменю по «/» в пути), управление, папка.
    fn plugins_menu(&mut self, ui: &mut egui::Ui) {
        let mut run: Option<(usize, usize)> = None;
        // команды разных плагинов с одним подменю — вместе: «Подменю» → [(подпись, плагин, команда)]
        let mut groups: Vec<(String, Vec<MenuItem>)> = Vec::new();
        for (pi, inst) in self.plugins.iter().enumerate() {
            for (ci, c) in inst.plugin.commands.iter().enumerate() {
                let parts: Vec<&str> = c.menu.split('/').map(str::trim).filter(|p| !p.is_empty()).collect();
                let (group, label) = match parts.as_slice() {
                    [] => (String::new(), c.menu.clone()),
                    [one] => (String::new(), one.to_string()),
                    [g, rest @ ..] => (g.to_string(), rest.join(" / ")),
                };
                let label = if inst.dev { format!("{label} ✱") } else { label };
                let item = (label, inst.plugin.name.clone(), pi, ci);
                match groups.iter_mut().find(|(g, _)| *g == group) {
                    Some((_, items)) => items.push(item),
                    None => groups.push((group, vec![item])),
                }
            }
        }
        let item = |ui: &mut egui::Ui, (label, hint, pi, ci): &MenuItem, run: &mut Option<(usize, usize)>| {
            if ui.button(label).on_hover_text(hint).clicked() {
                *run = Some((*pi, *ci));
                ui.close_menu();
            }
        };
        for (group, items) in &groups {
            if group.is_empty() {
                for it in items {
                    item(ui, it, &mut run);
                }
            } else {
                ui.menu_button(group, |ui| {
                    for it in items {
                        item(ui, it, &mut run);
                    }
                });
            }
        }
        if !self.plugins.is_empty() {
            ui.separator();
        }
        if ui.add(menu_icons::button("Управление плагинами…")).clicked() {
            self.show_plugins = true;
            ui.close_menu();
        }
        if ui.add(menu_icons::button("Открыть папку плагинов")).clicked() {
            if let Some(d) = plugins::dir() {
                let _ = std::fs::create_dir_all(&d);
                update::open_url(&d.display().to_string());
            }
            ui.close_menu();
        }
        if let Some((pi, ci)) = run {
            let c = &self.plugins[pi].plugin.commands[ci];
            let values: Vec<(String, f64)> = c.params.iter().map(|p| (p.id.clone(), p.default)).collect();
            if c.params.is_empty() {
                self.run_plugin(pi, ci, &values);
            } else {
                self.plugin_ask = Some((pi, ci, values));
            }
        }
    }

    /// Выполнить команду плагина над текущим слоем; всё, что плагин сделал, отменяется по слоям.
    fn run_plugin(&mut self, pi: usize, ci: usize, values: &[(String, f64)]) {
        if self.doc.layer(&self.selected).is_none_or(|l| l.children.is_some() || l.vector.is_some()) {
            self.status = tr("Плагин работает с обычным слоем — выберите его").to_string();
            return;
        }
        let (plugin, command) = (self.plugins[pi].plugin.clone(), self.plugins[pi].plugin.commands[ci].clone());
        let c = self.color();
        let sel = self.doc.selection.clone();
        let mut canvas = plugins::DocCanvas { doc: &mut self.doc, path: self.selected.clone(), color: [c.r(), c.g(), c.b()], touched: Vec::new(), created: 0 };
        let result = paint_plugin::run(&plugin, &command, values, &mut canvas, paint_plugin::Limits::default());
        let (touched, path, color) = (std::mem::take(&mut canvas.touched), canvas.path.clone(), canvas.color);
        for (p, orig) in touched {
            self.doc.move_commit(&p, orig, None, sel.clone());
        }
        self.selected = path;
        if color != [c.r(), c.g(), c.b()] {
            self.set_color(Color32::from_rgb(color[0], color[1], color[2]));
        }
        self.invalidate_all();
        self.thumbs.clear();
        self.dirty = true;
        let name = command.menu.rsplit('/').next().unwrap_or(&command.menu).to_string();
        match result {
            Ok(r) => {
                self.status = trf("«{0}»: готово за {1} с", &[&name, &format!("{:.2}", r.elapsed.as_secs_f32())]);
                self.plugin_log.extend(r.log.into_iter().map(|l| format!("{}: {l}", plugin.name)));
            }
            Err(e) => {
                self.status = trf("Ошибка плагина «{0}»: {1}", &[&plugin.name, &e.lines().next().unwrap_or("")]);
                self.plugin_log.push(format!("{}: {e}", plugin.name));
                self.show_plugins = true;
            }
        }
        let n = self.plugin_log.len();
        if n > 200 {
            self.plugin_log.drain(..n - 200);
        }
    }

    /// Окна плагинов: параметры команды, установка, управление.
    fn plugin_windows(&mut self, ctx: &egui::Context) {
        let mut go: Option<PluginAsk> = None;
        let mut close_ask = false;
        if let Some((pi, ci, values)) = self.plugin_ask.as_mut() {
            let c = self.plugins.get(*pi).and_then(|p| p.plugin.commands.get(*ci)).cloned();
            match c {
                None => close_ask = true,
                Some(c) => {
                    let title = c.menu.rsplit('/').next().unwrap_or(&c.menu).to_string();
                    let mut open = true;
                    crate::sai_ui::dialog(title).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                        ui.spacing_mut().slider_width = 180.0;
                        for (p, (_, v)) in c.params.iter().zip(values.iter_mut()) {
                            match &p.kind {
                                paint_plugin::ParamKind::Slider { min, max, step } => {
                                    let mut sl = egui::Slider::new(v, *min..=*max).text(&p.label);
                                    if *step > 0.0 {
                                        sl = sl.step_by(*step);
                                    }
                                    ui.add(sl);
                                }
                                paint_plugin::ParamKind::Check => {
                                    let mut b = *v >= 0.5;
                                    if ui.checkbox(&mut b, &p.label).changed() {
                                        *v = b as u8 as f64;
                                    }
                                }
                                paint_plugin::ParamKind::Choice(opts) => {
                                    let cur = (*v as usize).min(opts.len().saturating_sub(1));
                                    egui::ComboBox::from_label(&p.label).selected_text(opts.get(cur).cloned().unwrap_or_default()).show_ui(ui, |ui| {
                                        for (i, o) in opts.iter().enumerate() {
                                            if ui.selectable_label(i == cur, o).clicked() {
                                                *v = i as f64;
                                            }
                                        }
                                    });
                                }
                            }
                        }
                        ui.horizontal(|ui| {
                            if ui.button(tr("ОК")).clicked() {
                                go = Some((*pi, *ci, values.clone()));
                            }
                        });
                    });
                    if !open {
                        close_ask = true;
                    }
                }
            }
        }
        if close_ask || go.is_some() {
            self.plugin_ask = None;
        }
        if let Some((pi, ci, values)) = go {
            self.run_plugin(pi, ci, &values);
        }
        // установка
        let mut install = None;
        let mut close_install = false;
        if let Some((p, path)) = &self.plugin_install {
            let mut open = true;
            crate::sai_ui::dialog(tr("Установить плагин")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.heading(&p.name);
                ui.label(format!("{} {} · {}", p.id, p.version, p.author));
                if !p.description.is_empty() {
                    ui.label(&p.description);
                }
                ui.separator();
                ui.label(tr("Команды:"));
                for c in &p.commands {
                    ui.label(format!("  • {}", c.menu));
                }
                ui.separator();
                ui.label(tr("Плагин работает в песочнице: без доступа к файлам, сети и системе; меняет только открытый рисунок, и всё это отменяется."));
                ui.horizontal(|ui| {
                    if ui.button(tr("Установить")).clicked() {
                        install = Some(path.clone());
                    }
                });
            });
            if !open {
                close_install = true;
            }
        }
        if let Some(path) = install {
            self.status = match plugins::install(&path) {
                Ok(p) => trf("Плагин «{0}» установлен: меню «Плагины»", &[&p.name]),
                Err(e) => trf("Плагин не открылся: {0}", &[&e]),
            };
            self.reload_plugins();
            close_install = true;
        }
        if close_install {
            self.plugin_install = None;
        }
        // управление
        if self.show_plugins {
            let mut open = true;
            let mut remove = None;
            crate::sai_ui::dialog(tr("Плагины")).open(&mut open).default_width(420.0).show(ctx, |ui| {
                if self.plugins.is_empty() {
                    ui.label(tr("Плагинов нет. Установить — «Файл → Открыть» файл .gsplugin или перетащить его в окно."));
                }
                for (i, p) in self.plugins.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(&p.plugin.name).strong());
                        ui.label(format!("{} {}", p.plugin.version, if p.dev { tr("(из мастерской)") } else { "" }));
                        if !p.dev && ui.small_button(tr("Удалить")).clicked() {
                            remove = Some(i);
                        }
                    });
                    if !p.plugin.description.is_empty() {
                        ui.label(&p.plugin.description);
                    }
                }
                if !self.plugin_errors.is_empty() {
                    ui.separator();
                    ui.label(tr("Не загрузились:"));
                    for e in &self.plugin_errors {
                        ui.colored_label(Color32::from_rgb(190, 40, 40), e);
                    }
                }
                if !self.plugin_log.is_empty() {
                    ui.separator();
                    ui.label(tr("Журнал:"));
                    egui::ScrollArea::vertical().max_height(180.0).stick_to_bottom(true).show(ui, |ui| {
                        for l in &self.plugin_log {
                            ui.monospace(l);
                        }
                    });
                }
            });
            if let Some(i) = remove {
                let _ = std::fs::remove_file(&self.plugins[i].path);
                self.reload_plugins();
            }
            self.show_plugins = open;
        }
    }

    /// Кисти из мастерской: раз в секунду смотрим отметку `brushes/dev/.changed`; изменилась —
    /// кисти из `brushes/dev/` встают в сетку (кисть с тем же именем и подписью «Studio»
    /// заменяется, клавиша остаётся).
    fn check_studio(&mut self, ctx: &egui::Context) {
        if self.dev_checked.elapsed() < Duration::from_secs(1) {
            ctx.request_repaint_after(Duration::from_secs(1));
            return;
        }
        self.dev_checked = Instant::now();
        ctx.request_repaint_after(Duration::from_secs(1));
        if let Some(d) = plugins::dir() {
            let ps = std::fs::metadata(d.join("dev").join(".changed")).and_then(|m| m.modified()).ok();
            if ps.is_some() && ps != self.plugins_stamp {
                let first = self.plugins_stamp.is_none();
                self.plugins_stamp = ps;
                if !first || self.started.elapsed() > Duration::from_secs(3) {
                    self.reload_plugins();
                    self.status = trf("Плагины обновлены из мастерской: {0}", &[&self.plugins.iter().filter(|p| p.dev).map(|p| p.plugin.name.clone()).collect::<Vec<_>>().join(", ")]);
                }
            }
        }
        let Some(dir) = settings::dir().map(|d| d.join("brushes").join("dev")) else { return };
        let stamp = std::fs::metadata(dir.join(".changed")).and_then(|m| m.modified()).ok();
        if stamp.is_none() || stamp == self.dev_stamp {
            return;
        }
        let first = self.dev_stamp.is_none();
        self.dev_stamp = stamp;
        // при запуске прошлые кисти мастерской не подхватываются — только новые экспорты
        if first && self.started.elapsed() < Duration::from_secs(3) {
            return;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "gsbrush"))
            .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
            .collect();
        files.sort();
        // только то, что изменилось за последние секунды перед отметкой
        let since = stamp.and_then(|t| t.checked_sub(Duration::from_secs(5)));
        let mut names = Vec::new();
        for (_, p) in files.into_iter().filter(|(t, _)| since.is_none_or(|s| *t >= s)) {
            let Ok(f) = paint_formats::pack::read(&p) else { continue };
            for mut brush in paint_brush::from_files(&f, tr("Кисть")) {
                brush.extra = "Studio".into();
                let name = brush.custom.clone().unwrap_or_default();
                match self.brushes.iter().position(|b| b.extra == "Studio" && b.custom == brush.custom) {
                    Some(i) => {
                        self.brushes[i].brush = brush;
                        self.brush = i;
                    }
                    None => {
                        self.brushes.push(BrushTool { brush, key: None, reserved: None, before_restore: None, group: 0, lib_id: None });
                        self.brush = self.brushes.len() - 1;
                    }
                }
                names.push(name);
            }
        }
        if !names.is_empty() {
            self.tool = Tool::Brush;
            self.grain_names = None;
            self.status = trf("Из мастерской: {0}", &[&names.join(", ")]);
            ctx.request_repaint();
        }
    }

    /// Сохранить кисть `i` или все инструменты сетки (`None`) в файл.
    fn save_brush_file(&mut self, path: PathBuf, i: Option<usize>) {
        let list: Vec<(&paint_brush::Brush, String)> = match i {
            Some(i) => vec![(&self.brushes[i].brush, self.brushes[i].full_name())],
            None => self.brushes.iter().map(|b| (&b.brush, b.full_name())).collect(),
        };
        self.status = match paint_brush::save(&path, &list) {
            Ok(()) => trf("Сохранено: {0}", &[&path.display()]),
            Err(e) => trf("Не удалось сохранить {0}: {1}", &[&path.display(), &e]),
        };
    }

    /// Открыть файл кисти или набора: кисти встают в конец сетки, их картинки — в свою папку.
    fn open_brush_file(&mut self, path: &std::path::Path) {
        let files = match paint_formats::pack::read(path) {
            Ok(f) => f,
            Err(e) => {
                self.status = trf("Кисть не открылась: {0}", &[&e]);
                return;
            }
        };
        let list = paint_brush::from_files(&files, tr("Кисть"));
        if list.is_empty() {
            self.status = tr("В файле нет кистей GrazySAI").to_string();
            return;
        }
        let added = list.len();
        self.brushes.extend(list.into_iter().map(|brush| BrushTool { brush, key: None, reserved: None, before_restore: None, group: 0, lib_id: None }));
        self.brush = self.brushes.len() - 1;
        self.tool = Tool::Brush;
        self.grain_names = None;
        self.status = trf("Кистей добавлено в сетку: {0}", &[&added]);
    }

    /// Пресет Krita `.kpp` или набор `.bundle` — новыми инструментами в конец сетки.
    fn import_krita(&mut self, path: &std::path::Path) {
        let bundle = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bundle"));
        let r = if bundle { paint_formats::krita::load_bundle(path) } else { paint_formats::krita::load_kpp(path).map(|b| vec![b]) };
        match r {
            Ok(b) => self.add_imported(&b, "Krita"),
            Err(e) => self.status = trf("Кисть Krita не открылась: {0}", &[&e]),
        }
    }

    /// Чужие кисти (CSP, Krita) — инструментами сетки; `from` — подпись во второй строке ячейки.
    fn add_imported(&mut self, brushes: &[paint_formats::brush_tip::ImportedBrush], from: &str) {
        let mut skipped: Vec<&str> = Vec::new();
        for b in brushes {
            let t = imported_brush(b, from, "");
            for s in &b.skipped {
                if !skipped.contains(s) {
                    skipped.push(s);
                }
            }
            self.brushes.push(BrushTool { brush: t, key: None, reserved: None, before_restore: None, group: self.tool_group, lib_id: None });
        }
        self.after_import(brushes, from, skipped);
    }

    fn after_import(&mut self, brushes: &[paint_formats::brush_tip::ImportedBrush], from: &str, skipped: Vec<&str>) {
        if brushes.is_empty() {
            return;
        }
        self.brush = self.brushes.len() - 1;
        self.tool = Tool::Brush;
        self.grain_names = None;
        let added = match brushes {
            [one] => trf("Кисть {0} «{1}» добавлена в сетку", &[&from, &one.name]),
            many => trf("Кистей {0} добавлено в сетку: {1}", &[&from, &many.len()]),
        };
        let label = |s: &str| tr_skipped(s).to_string();
        let skipped: Vec<String> = skipped.iter().map(|s| label(s)).collect();
        self.status = if skipped.is_empty() { added } else { format!("{added}. {}", trf("Нет в GrazySAI, пропущено: {0}", &[&skipped.join(", ")])) };
    }

    /// Кисти из файла — в библиотеку (каждая — своей карточкой; исходный файл копируется в
    /// `library/originals`), окно библиотеки открывается на «Новых».
    fn import_to_library(&mut self, path: &std::path::Path) {
        self.import_batch(vec![path.to_path_buf()]);
    }

    /// Пачка файлов и папок (папки — со всеми кистями внутри, до 4 уровней): всё — в библиотеку,
    /// итог — одной строкой, окно библиотеки — на «Новых».
    fn import_batch(&mut self, paths: Vec<PathBuf>) {
        fn walk(p: &std::path::Path, depth: u32, out: &mut Vec<PathBuf>) {
            if out.len() >= 5000 {
                return;
            }
            if p.is_dir() {
                if depth == 0 {
                    return;
                }
                let Ok(rd) = std::fs::read_dir(p) else { return };
                let mut list: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                list.sort();
                for q in list {
                    walk(&q, depth - 1, out);
                }
            } else if library::is_brush_file(p) {
                out.push(p.to_path_buf());
            }
        }
        let mut files = Vec::new();
        for p in &paths {
            walk(p, 4, &mut files);
        }
        if files.is_empty() {
            self.status = tr("Файлов кистей не найдено").to_string();
            return;
        }
        let (mut added, mut failed) = (0usize, Vec::new());
        let mut skipped: Vec<String> = Vec::new();
        for f in &files {
            match self.import_one(f) {
                Ok((n, sk)) => {
                    added += n;
                    skipped.extend(sk);
                }
                Err(e) => failed.push(format!("{}: {e}", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())),
            }
        }
        if let Some(lib) = &self.lib {
            lib.save();
        }
        skipped.sort();
        skipped.dedup();
        self.grain_names = None;
        if added > 0 {
            self.lib_win.open = true;
            self.lib_win.filter = library::Filter::New;
        }
        let mut msg = trf("В библиотеку добавлено кистей: {0} из файлов: {1}", &[&added, &files.len()]);
        if !skipped.is_empty() {
            let names: Vec<&str> = skipped.iter().map(|s| tr_skipped(s)).collect();
            msg = format!("{msg}. {}", trf("Нет в GrazySAI, пропущено: {0}", &[&names.join(", ")]));
        }
        if !failed.is_empty() {
            msg = format!("{msg}. {}", trf("Не добавились: {0}", &[&failed.join("; ")]));
        }
        self.status = msg;
    }

    /// Кисти одного файла — в библиотеку (без сохранения сведений): сколько добавлено и что
    /// пропущено при переносе.
    fn import_one(&mut self, path: &std::path::Path) -> Result<(usize, Vec<String>), String> {
        let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
        let set = if ext == "saitdat" || ext == "saitgrp" { sai2_set(path) } else { path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() };
        // кисть с картинкой-отпечатком (GIMP, Photoshop): карандаш с этим отпечатком
        let tip_brush = |tip: String, random: bool| {
            let mut b = ToolKind::Pencil.new_brush();
            b.params.size = 40.0;
            b.params.spacing = 0.1;
            b.grain.tip = Some(tip);
            b.grain.tip_random = random;
            b
        };
        let res: Result<Imported, String> = (|| {
            let mut skipped = Vec::new();
            Ok(match ext.as_str() {
                "sut" | "bfps" => {
                    let list = paint_formats::csp::load(path).map_err(|e| e.to_string())?;
                    skipped = list.iter().flat_map(|b| b.skipped.clone()).collect();
                    (list.iter().map(|b| (imported_brush(b, "CSP", &set), b.name.clone())).collect(), "Clip Studio", skipped)
                }
                "kpp" | "bundle" => {
                    let list = if ext == "bundle" { paint_formats::krita::load_bundle(path) } else { paint_formats::krita::load_kpp(path).map(|b| vec![b]) }.map_err(|e| e.to_string())?;
                    skipped = list.iter().flat_map(|b| b.skipped.clone()).collect();
                    (list.iter().map(|b| (imported_brush(b, "Krita", &set), b.name.clone())).collect(), "Krita", skipped)
                }
                "abr" => {
                    let list = std::fs::read(path).map_err(|e| e.to_string()).and_then(|d| paint_formats::brush_tip::abr_brushes(&d).map_err(|e| e.to_string()))?;
                    skipped = list.iter().flat_map(|b| b.skipped.clone()).collect();
                    (list.iter().map(|b| (imported_brush(b, "Photoshop", &set), b.name.clone())).collect(), "Photoshop", skipped)
                }
                "saitdat" | "saitgrp" => {
                    // инструмент или группа своих инструментов SAI 2 (папка `custool`)
                    let dir = path.parent().unwrap_or(std::path::Path::new("."));
                    let read = |id: &str| -> Option<paint_brush::sai2_tool::Sai2Tool> {
                        let t = paint_brush::sai2_tool::parse(&std::fs::read_to_string(dir.join(format!("{id}.saitdat"))).ok()?);
                        // ссылка на инструмент другой группы
                        t.or_else(|| {
                            let v = paint_brush::sai2_tool::values(&std::fs::read_to_string(dir.join(format!("{id}.saitlnk"))).ok()?);
                            paint_brush::sai2_tool::parse(&std::fs::read_to_string(dir.join(format!("{}.saitdat", v.get("tarid")?))).ok()?)
                        })
                    };
                    let tools: Vec<paint_brush::sai2_tool::Sai2Tool> = if ext == "saitgrp" {
                        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
                        let (_, cells) = paint_brush::sai2_tool::parse_group(&text).ok_or_else(|| tr("Не группа инструментов SAI 2").to_string())?;
                        cells.iter().filter_map(|(_, id)| read(&id.to_string())).collect()
                    } else {
                        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
                        vec![paint_brush::sai2_tool::parse(&text).ok_or_else(|| tr("Не инструмент SAI 2").to_string())?]
                    };
                    let mut out = Vec::new();
                    for t in &tools {
                        match paint_brush::sai2_tool::to_brush(t) {
                            Ok(mut b) => {
                                b.extra = "SAI 2".to_string();
                                let name = if t.name.is_empty() { tr(b.kind.label()).to_string() } else { t.name.clone() };
                                out.push((b, name));
                            }
                            Err(_) if paint_brush::sai2_tool::is_panel_tool(&t.tid) => {}
                            Err(_) => skipped.push("бинарные инструменты контура"),
                        }
                    }
                    skipped.dedup();
                    (out, "SAI 2", skipped)
                }
                "ini" => {
                    // форма россыпи SAI 2: настройки и картинка `.bmp` рядом (белое — форма)
                    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
                    let mut b = paint_brush::sai2_tool::scatter_brush(&text).ok_or_else(|| tr("Не форма россыпи SAI 2").to_string())?;
                    let bmp = std::fs::read(path.with_extension("bmp")).map_err(|e| e.to_string())?;
                    let tex = paint_core::paper::PaperTexture::from_bmp(&bmp).ok_or_else(|| tr("Картинка формы не прочитана").to_string())?;
                    let st = paint_core::Stamp::new(tex.width, tex.height, tex.gray, None);
                    let saved = paint_core::paper::save_tip(&format!("SAI 2 {set}"), &paint_formats::brush_tip::shrink(st, paint_formats::brush_tip::MAX_SIDE)).map_err(|e| e.to_string())?;
                    b.grain.tip = Some(saved);
                    b.custom = Some(set.clone());
                    b.extra = "SAI 2".to_string();
                    (vec![(b, set.clone())], "SAI 2", skipped)
                }
                "gbr" | "gih" => {
                    let (name, cells, random) = paint_formats::brush_tip::load_all(path).map_err(|e| e.to_string())?;
                    let saved = paint_core::paper::save_tips(&name, &cells).map_err(|e| e.to_string())?;
                    (vec![(tip_brush(saved, random), name)], "GIMP", skipped)
                }
                _ => {
                    let files = paint_formats::pack::read(path).map_err(|e| e.to_string())?;
                    let list = paint_brush::from_files(&files, tr("Кисть"));
                    (list.into_iter().map(|b| { let n = b.custom.clone().unwrap_or_else(|| tr(b.kind.label()).to_string()); (b, n) }).collect(), "GrazySAI", skipped)
                }
            })
        })();
        let lib = self.lib.as_mut().ok_or_else(|| tr("нет папки настроек").to_string())?;
        let (list, source, skipped) = res?;
        if list.is_empty() {
            return Err(tr("В файле нет кистей").to_string());
        }
        lib.keep_original(path);
        let mut added = 0;
        for (b, name) in &list {
            // та же кисть того же набора уже есть — второй раз не добавляется
            if lib.entries.iter().any(|e| e.source == source && e.set == set && e.name == *name) {
                continue;
            }
            if lib.add(b, name, source, &set).is_ok() {
                added += 1;
            }
        }
        Ok((added, skipped.into_iter().map(str::to_string).collect()))
    }

    /// Окно библиотеки: отдельным окном системы (можно унести на другой монитор, «поверх
    /// других окон») или плавающим внутри главного.
    fn library_window(&mut self, ctx: &egui::Context) {
        if !self.lib_win.open || self.lib.as_ref().is_none_or(|l| l.entries.is_empty()) {
            self.lib_win.open = false;
            self.lib_win.shown = None;
            return;
        }
        // открытое при запуске (файлы кистей в командной строке) — после того, как появится
        // главное окно: иначе оно ляжет поверх
        if self.started.elapsed() < Duration::from_millis(1500) {
            ctx.request_repaint_after(Duration::from_millis(200));
            return;
        }
        // только что открытое отдельное окно — поверх главного (иначе система ставит его под ним)
        let raise = self.lib_win.shown.get_or_insert_with(std::time::Instant::now).elapsed() < Duration::from_millis(1500);
        if raise {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let title = format!("{} — GrazySAI", tr("Библиотека кистей"));
        let mut closed = false;
        if self.lib_win.separate {
            let level = if self.lib_win.on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
            let builder = egui::ViewportBuilder::default().with_title(title.clone()).with_inner_size([900.0, 560.0]).with_min_inner_size([360.0, 240.0]).with_window_level(level);
            ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("brush_library"), builder, |ctx, class| {
                if class == egui::ViewportClass::Embedded {
                    let mut open = true;
                    crate::sai_ui::dialog(&title).id(egui::Id::new("lib_win")).open(&mut open).default_size([900.0, 560.0]).show(ctx, |ui| self.library_ui(ui));
                    closed = !open;
                } else {
                    if raise {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    egui::CentralPanel::default().show(ctx, |ui| self.library_ui(ui));
                    closed = ctx.input(|i| i.viewport().close_requested());
                }
            });
        } else {
            let mut open = true;
            crate::sai_ui::dialog(&title).id(egui::Id::new("lib_win")).open(&mut open).default_size([900.0, 560.0]).show(ctx, |ui| self.library_ui(ui));
            closed = !open;
        }
        if closed {
            self.lib_win.open = false;
            // просмотренные — уже не «новые»
            if let Some(lib) = self.lib.as_mut() {
                let mut changed = false;
                for e in lib.entries.iter_mut().filter(|e| e.new) {
                    e.new = false;
                    changed = true;
                }
                if changed {
                    lib.save();
                }
            }
            if self.lib_win.filter == library::Filter::New {
                self.lib_win.filter = library::Filter::All;
            }
            self.save_settings();
        }
    }

    /// Содержимое окна библиотеки: разделы слева, поиск и вид сверху, карточки, сведения снизу.
    fn library_ui(&mut self, ui: &mut egui::Ui) {
        use library::Filter;
        let Some(lib) = self.lib.as_ref() else { return };
        let (sources, sets, tags) = lib.groups();
        let entries = lib.entries.clone();
        let count = |f: &Filter| entries.iter().filter(|e| f.matches(e, "")).count();
        // верхняя строка
        let mut add = false;
        // строка переносится: в узком окне карточки не уходят за край
        ui.horizontal_wrapped(|ui| {
            if ui.add(menu_icons::button("Добавить…")).on_hover_text(tr("Добавить файлы кистей; можно и перетащить файлы или папку в окно программы")).clicked() {
                add = true;
            }
            ui.separator();
            ui.add(egui::TextEdit::singleline(&mut self.lib_win.search).hint_text(tr("Поиск по имени, набору, метке")).desired_width(200.0));
            ui.separator();
            ui.add(egui::Slider::new(&mut self.lib_win.card, 100.0..=260.0).show_value(false)).on_hover_text(tr("Размер карточек"));
            ui.selectable_value(&mut self.lib_win.list, false, tr("Карточки"));
            ui.selectable_value(&mut self.lib_win.list, true, tr("Список"));
            ui.separator();
            ui.checkbox(&mut self.lib_win.separate, tr("Отдельным окном")).on_hover_text(tr("Своё окно системы — можно унести на другой монитор"));
            ui.add_enabled(self.lib_win.separate, egui::Checkbox::new(&mut self.lib_win.on_top, tr("Поверх других окон")));
        });
        ui.separator();
        let mut pick_filter = None;
        let mut take = None;
        let mut act: Option<(String, u8)> = None;
        let filter = self.lib_win.filter.clone();
        let search = self.lib_win.search.clone();
        let shown: Vec<library::Entry> = entries.iter().filter(|e| filter.matches(e, &search)).cloned().collect();
        ui.horizontal_top(|ui| {
            // разделы
            ui.vertical(|ui| {
            ui.set_width(170.0);
            egui::ScrollArea::vertical().id_salt("lib_nav").max_height(ui.available_height()).show(ui, |ui| {
                ui.set_width(165.0);
                for (f, name) in [(Filter::All, tr("Все")), (Filter::Fav, tr("Избранное")), (Filter::New, tr("Новые"))] {
                    let n = count(&f);
                    if ui.selectable_label(filter == f, format!("{name} ({n})")).clicked() {
                        pick_filter = Some(f);
                    }
                }
                let block = |ui: &mut egui::Ui, head: &str, items: &[String], make: &dyn Fn(String) -> Filter, pick: &mut Option<Filter>| {
                    if items.is_empty() {
                        return;
                    }
                    ui.add_space(4.0);
                    ui.weak(head);
                    for it in items {
                        let f = make(it.clone());
                        let n = count(&f);
                        if ui.selectable_label(filter == f, format!("  {it} ({n})")).clicked() {
                            *pick = Some(f);
                        }
                    }
                };
                block(ui, tr("Откуда"), &sources, &Filter::Source, &mut pick_filter);
                block(ui, tr("Наборы"), &sets, &Filter::Set, &mut pick_filter);
                block(ui, tr("Метки"), &tags, &Filter::Tag, &mut pick_filter);
            });
            });
            ui.separator();
            // карточки
            ui.vertical(|ui| {
                if shown.is_empty() {
                    ui.weak(tr("Ничего не найдено"));
                }
                let card = self.lib_win.card;
                let list = self.lib_win.list;
                let sel = self.lib_win.sel.clone();
                egui::ScrollArea::vertical().id_salt("lib_cards").max_height(ui.available_height() - 64.0).max_width(ui.available_width()).auto_shrink([false, false]).show(ui, |ui| {
                    let per_row = if list { 1 } else { ((ui.available_width() + 6.0) / (card + 6.0)).floor().max(1.0) as usize };
                    for row in shown.chunks(per_row) {
                        ui.horizontal(|ui| {
                            for e in row {
                                let tex = self.lib_tex.get(&e.id).cloned().or_else(|| {
                                    let lib = self.lib.as_ref()?;
                                    let (w, h, rgba) = lib.preview(&e.id)?;
                                    // образец на шашке, как над настройками кисти
                                    let mut px = Vec::with_capacity(rgba.len());
                                    for (i, p) in rgba.as_chunks::<4>().0.iter().enumerate() {
                                        let (x, y) = (i as u32 % w, i as u32 / w);
                                        let bg = if (x / 6 + y / 6).is_multiple_of(2) { 255u32 } else { 232 };
                                        let a = p[3] as u32;
                                        px.extend((0..3).map(|c| ((p[c] as u32 * a + bg * (255 - a)) / 255) as u8));
                                        px.push(255);
                                    }
                                    let t = ui.ctx().load_texture(format!("lib-{}", e.id), egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px), egui::TextureOptions::LINEAR);
                                    self.lib_tex.insert(e.id.clone(), t.clone());
                                    Some(t)
                                });
                                let selected = sel.as_deref() == Some(e.id.as_str());
                                let size = if list { Vec2::new(ui.available_width(), 34.0) } else { Vec2::new(card, card * 0.25 + 30.0) };
                                let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
                                let p = ui.painter_at(rect);
                                p.rect_filled(rect, 3.0, if selected { sai_ui::select_bg() } else { sai_ui::gray(250) });
                                p.rect_stroke(rect, 3.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
                                let img = if list { Rect::from_min_size(rect.min + Vec2::new(4.0, 4.0), Vec2::new(104.0, 26.0)) } else { Rect::from_min_size(rect.min + Vec2::new(4.0, 4.0), Vec2::new(card - 8.0, card * 0.25)) };
                                if let Some(t) = &tex {
                                    p.image(t.id(), img, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                                }
                                let star = if e.fav { "★ " } else { "" };
                                let new = if e.new { " •" } else { "" };
                                let (tpos, maxw) = if list { (Pos2::new(img.right() + 8.0, rect.top() + 4.0), rect.width() - 120.0) } else { (Pos2::new(rect.left() + 5.0, img.bottom() + 3.0), card - 10.0) };
                                sai_ui::fit_text(&p, tpos, egui::Align2::LEFT_TOP, &format!("{star}{}{new}", e.name), maxw, 12.0, sai_ui::ink());
                                sai_ui::fit_text(&p, tpos + Vec2::new(0.0, 14.0), egui::Align2::LEFT_TOP, &format!("{} · {}", e.source, e.set), maxw, 10.0, sai_ui::gray(120));
                                let r = r.on_hover_text(tr("Щелчок — выбрать, двойной щелчок — взять в сетку"));
                                if r.clicked() {
                                    act = Some((e.id.clone(), 0));
                                }
                                if r.double_clicked() {
                                    take = Some(e.id.clone());
                                }
                                r.context_menu(|ui| {
                                    if ui.add(menu_icons::button("Взять в сетку")).clicked() {
                                        take = Some(e.id.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button(if e.fav { tr("Убрать из избранного") } else { tr("В избранное") }).clicked() {
                                        act = Some((e.id.clone(), 1));
                                        ui.close_menu();
                                    }
                                    if ui.add(menu_icons::button("Удалить из библиотеки")).clicked() {
                                        act = Some((e.id.clone(), 2));
                                        ui.close_menu();
                                    }
                                });
                            }
                        });
                    }
                });
                // выбранная кисть: имя, метки, «Взять в сетку»
                ui.separator();
                let sel_entry = self.lib_win.sel.as_ref().and_then(|id| self.lib.as_ref()?.entries.iter().find(|e| &e.id == id).cloned());
                if let Some(e) = sel_entry {
                    ui.horizontal(|ui| {
                        let mut name = self.lib_win.rename.clone().unwrap_or_else(|| e.name.clone());
                        ui.label(tr("Название:"));
                        let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(170.0));
                        if r.changed() {
                            self.lib_win.rename = Some(name.clone());
                        }
                        if r.lost_focus() && !name.trim().is_empty() && name != e.name {
                            if let Some(en) = self.lib.as_mut().and_then(|l| l.get_mut(&e.id)) {
                                en.name = name.trim().to_string();
                            }
                            act = Some((e.id.clone(), 3));
                        }
                        ui.label(tr("Метки:"));
                        if self.lib_win.tag.is_empty() {
                            self.lib_win.tag = e.tags.join(", ");
                        }
                        let r = ui.add(egui::TextEdit::singleline(&mut self.lib_win.tag).hint_text(tr("через запятую")).desired_width(150.0));
                        if r.lost_focus() {
                            let tags: Vec<String> = self.lib_win.tag.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).collect();
                            if let Some(en) = self.lib.as_mut().and_then(|l| l.get_mut(&e.id)) {
                                en.tags = tags;
                            }
                            act = Some((e.id.clone(), 3));
                        }
                        if ui.button(tr("Взять в сетку")).clicked() {
                            take = Some(e.id.clone());
                        }
                    });
                } else {
                    ui.weak(tr("Щелчок по карточке — выбрать; двойной щелчок — взять в сетку (группа «Библиотека»)"));
                }
            });
        });
        if let Some(f) = pick_filter {
            self.lib_win.filter = f;
        }
        match act {
            Some((id, 0)) => {
                if self.lib_win.sel.as_deref() != Some(id.as_str()) {
                    self.lib_win.rename = None;
                    self.lib_win.tag.clear();
                }
                self.lib_win.sel = Some(id);
            }
            Some((id, 1)) => {
                if let Some(lib) = self.lib.as_mut() {
                    if let Some(e) = lib.get_mut(&id) {
                        e.fav = !e.fav;
                    }
                    lib.save();
                }
            }
            Some((id, 2)) => {
                if let Some(lib) = self.lib.as_mut() {
                    lib.remove(&id);
                    lib.save();
                }
                self.lib_tex.remove(&id);
                if self.lib_win.sel.as_deref() == Some(id.as_str()) {
                    self.lib_win.sel = None;
                }
            }
            Some((_, 3)) => {
                if let Some(lib) = &self.lib {
                    lib.save();
                }
            }
            _ => {}
        }
        if let Some(id) = take {
            self.take_from_library(&id);
        }
        if add {
            let dir = std::env::current_dir().unwrap_or_default().join("x");
            if !self.native_dialog(files::Ask::LibraryAdd, &dir) {
                self.status = String::from(tr("Перетащите файлы кистей в окно — они попадут в библиотеку"));
            }
        }
    }

    /// Взять кисть библиотеки в сетку — в группу «Библиотека» (уже взятая просто выбирается).
    fn take_from_library(&mut self, id: &str) {
        if let Some(i) = self.brushes.iter().position(|b| b.lib_id.as_deref() == Some(id)) {
            self.brush = i;
            self.tool = Tool::Brush;
            return;
        }
        let Some(lib) = self.lib.as_mut() else { return };
        let Some(mut brush) = lib.load(id) else {
            self.status = tr("Кисть библиотеки не открылась").to_string();
            return;
        };
        let entry = lib.get_mut(id).map(|e| {
            e.new = false;
            e.clone()
        });
        lib.save();
        if let Some(e) = &entry {
            brush.custom = Some(e.name.clone());
            brush.extra = e.source.clone();
        }
        let gname = tr("Библиотека").to_string();
        let group = match self.tool_groups.iter().position(|g| *g == gname) {
            Some(g) => g,
            None => {
                self.tool_groups.push(gname);
                self.tool_groups.len() - 1
            }
        };
        self.brushes.push(BrushTool { brush, key: None, reserved: None, before_restore: None, group, lib_id: Some(id.to_string()) });
        self.brush = self.brushes.len() - 1;
        self.tool = Tool::Brush;
        self.grain_names = None;
        self.status = trf("Кисть «{0}» — в группе «{1}»", &[&entry.map(|e| e.name).unwrap_or_default(), &tr("Библиотека")]);
    }

    /// Содержимое окна пресетов: карточки (плитки с именами и значками вида или полосы
    /// образцов мазка), внизу «импорт» слева и «новый», «обновить», «поделиться» справа.
    /// Щелчок по карточке применяет пресет, двойной щелчок по имени — переименование.
    /// Ширина колонки категорий в окне «Параметры кисти» и зазор до правой колонки:
    /// по половине символа (6 pt) с каждой стороны разделителя.
    const BP_SIDEBAR_W: f32 = 104.0;
    const BP_SIDEBAR_GAP: f32 = 12.0;
    /// Ширина кнопки категории в левой колонке: вся строка с отступами 6 pt по краям.
    const BP_SIDEBAR_BTN_W: f32 = 92.0;
    /// Высота окна по умолчанию: дальше её меняет только тяга за нижнюю полоску.
    const BP_H_DEFAULT: f32 = 420.0;

    /// Высота правой колонки окна «Параметры кисти»: не меньше высоты содержимого
    /// выбранной категории, чтобы строки не обрезались у нижней полосы тяги; больше —
    /// только если окно растянули вручную. Сверху ограничена экраном (`list_cap`).
    fn bp_height(&self, list_cap: f32) -> f32 {
        let user = self.bp_h.unwrap_or(Self::BP_H_DEFAULT);
        let fit = if self.bp_content_tab == self.bp_tab { self.bp_content_h } else { 0.0 };
        user.max(fit).clamp(160.0, list_cap)
    }

    /// Плавающее окно «Параметры кисти»: рамка, ширина и тяга высоты снизу — как у окна
    /// пресетов. Внутри — колонка категорий (как в C3: базовые / форма / смешивание)
    /// и справа разделы выбранной категории.
    fn brush_params_window(&mut self, ctx: &egui::Context) {
        if self.startup_new || !self.params_open {
            return;
        }
        let scr = ctx.screen_rect();
        let mon = ctx.input(|i| i.viewport().monitor_size);
        let ppp = ctx.pixels_per_point().max(1.0);
        let mut space = scr.size();
        if let Some(m) = mon {
            if space.x > m.x || space.y > m.y {
                space = space / ppp;
            }
            space = Vec2::new(space.x.min(m.x), space.y.min(m.y));
        }
        // Тело окна: слева колонка категорий, справа прежняя колонка параметров.
        // Тёмную полосу заголовка рисует общее окно диалога; по всем краям — половина
        // символа (сверху — половина строки текста), как просили для новых рамок.
        let body_font = ctx.style().text_styles.get(&egui::TextStyle::Body).cloned().unwrap_or_else(|| egui::FontId::proportional(12.0));
        let half_text = ctx.fonts(|f| f.row_height(&body_font)) * 0.5;
        let half_char = ctx.fonts(|f| f.glyph_width(&body_font, '中')) * 0.5;
        let win_w = (sai_ui::TOOLS_PANEL_W - 9.0 + Self::BP_SIDEBAR_W + Self::BP_SIDEBAR_GAP + 2.0 * half_char).max(120.0);
        let list_cap = (space.y - 190.0).max(200.0);
        // окно должно быть ровно по содержимому: фиксированная высота панели + полоска тяги,
        // иначе под содержимым остаётся пустой белый «хвост» до default_height
        let body_h = self.bp_height(list_cap) + 14.0 + half_text + half_char;
        // встаём справа от окна пресетов, если оно уже показано; иначе — у левого края холста
        let beside = ctx
            .memory(|m| m.area_rect(egui::Id::new("presets_window")))
            .map(|r| egui::pos2(r.right() + 8.0, r.top()))
            .unwrap_or(egui::pos2(sai_ui::TOOLS_PANEL_W + 250.0, 96.0));
        // то же ручное перетаскивание за заголовок, что у окна пресетов
        let area_id = egui::Id::new("brush_params_window");
        let pos_id = egui::Id::new("brush_params_window_pos");
        let grab_id = egui::Id::new("brush_params_window_grab");
        let title_h = window_title_height(ctx);
        let mut pos = ctx
            .data(|d| d.get_temp::<egui::Pos2>(pos_id))
            .or_else(|| ctx.memory(|m| m.area_rect(area_id)).map(|r| r.min))
            .unwrap_or(beside);
        let dragging = drag_window_by_title(ctx, area_id, pos_id, grab_id, &mut pos, title_h, self.hwnd, self.ppp);
        let known = ctx.data(|d| d.get_temp::<egui::Pos2>(pos_id)).is_some();
        ctx.data_mut(|d| d.insert_temp(pos_id, pos));
        let mut win = crate::sai_ui::dialog(tr("Параметры кисти"))
            .id(area_id)
            .movable(false)
            // панель параметров больше не сворачивается: треугольник в заголовке убран
            .collapsible(false)
            // рамка только сверху (полоса заголовка): слева, справа и снизу — без тёмного поля
            .top_frame()
            .padding(egui::Margin { left: half_char, right: half_char, top: half_text, bottom: half_char })
            .default_pos(beside);
        if known || dragging {
            win = win.current_pos(pos);
        }
        win
            .default_width(win_w)
            // окно ровно по содержимому: полоса заголовка + фиксированная панель + полоска тяги
            .default_height(body_h + crate::sai_ui::dialog_title_h(ctx.pixels_per_point()))
            .min_width(win_w)
            .max_width(win_w)
            .resizable(false)
            .show(ctx, |ui| self.brush_params_panel(ui, list_cap));
        if let Some(rect) = ctx.memory(|m| m.area_rect(area_id)) {
            ctx.data_mut(|d| d.insert_temp(pos_id, rect.min));
        }
    }

    /// Содержимое окна «Параметры кисти»: слева категории (как в C3), справа строки
    /// выбранной категории с прежней шириной колонок; высоту тянут за полоску внизу окна.
    /// «Базовые параметры» — форма и отпечаток кисти (как «基本参数» в C3), «Управление формой» —
    /// угол, динамика и отклик на нажим, «Россыпь» — россыпь, «Цвет» — цветовые разбросы россыпи,
    /// «Зерно» — процедурное зерно, «Текстура» — текстура кисти, «Влажный край» — влажный край,
    /// «Смешивание» — смешивание. У однорежимных категорий (Россыпь, Зерно, Влажный край)
    /// переключатель включения вынесен в левую колонку к кнопке.
    fn brush_params_panel(&mut self, ui: &mut egui::Ui, list_cap: f32) {
        // верхняя граница светлого содержимого — после отступа пол-строки сверху (padding окна)
        let divider_top = ui.cursor().top();
        let inner_w = ui.available_width().max(120.0);
        ui.set_min_width(inner_w);
        let full_w = ui.max_rect().width();
        // правая колонка сохраняет прежнюю ширину панели кистей — строки не едут
        let content_w = (full_w - Self::BP_SIDEBAR_W - Self::BP_SIDEBAR_GAP).max(120.0);
        let (blot_names, tex_names, _bristle_names, tip_names) = self.grain_names.clone().unwrap_or_default();
        let plugin_dyns: Vec<(String, String)> = self.plugins.iter().flat_map(|p| p.plugin.dynamics.iter().map(move |(n, _)| (format!("{}/{n}", p.plugin.id), format!("{} — {n}", p.plugin.name)))).collect();
        let mut add_tip = false;
        let mut add_blot = false;
        let mut misc_act: Option<GridAction> = None;
        let kind = self.brushes[self.brush].brush.kind;
        let simple_tip = matches!(kind, ToolKind::Binary | ToolKind::PixelPen | ToolKind::BinEraser | ToolKind::BinSelPen | ToolKind::BinSelErs);
        let selection_tip = matches!(kind, ToolKind::SelPen | ToolKind::SelErs | ToolKind::BinSelPen | ToolKind::BinSelErs);
        let show_form_tex = !simple_tip && !selection_tip;
        let show_scatter = matches!(kind, ToolKind::AirBrush | ToolKind::Brush | ToolKind::EffectPen | ToolKind::Scatter);
        let show_wet = matches!(kind, ToolKind::Brush | ToolKind::Water);
        let show_misc = !simple_tip && !selection_tip;
        // высота окна: не меньше содержимого категории (иначе нижние строки прячутся под
// полосой тяги) и не меньше выставленной пользователем; по содержимому вкладки
// окно подгоняется только вверх — ужать его ниже строк нельзя.
        let h = self.bp_height(list_cap);
        let mut divider_x = 0.0_f32;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            // категории: базовые параметры / управление формой / россыпь / цвет / зерно /
            // текстура / влажный край / смешивание; у однорежимных категорий переключатель
            // включения вложен в саму кнопку слева от подписи, подписи выровнены по левому краю.
            let side = ui.allocate_ui_with_layout(
                Vec2::new(Self::BP_SIDEBAR_W, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(Self::BP_SIDEBAR_W);
                    // строки ставим вручную от самого левого края содержимого (3 pt от края
                    // панели — это левый отступ рамки). Зазор между строками тоже 3 pt,
                    // высота плашки выбранной категории — 24 pt, как было.
                    let gap = 3.0_f32;
                    let row_w = Self::BP_SIDEBAR_W;
                    let x0 = ui.max_rect().left();
                    let mut y = ui.max_rect().top();
                    let mut tab = self.bp_tab.min(7);
                    for (i, name) in [tr("Базовые параметры"), tr("Управление формой"), tr("Россыпь"), tr("Цвет"), tr("Зерно"), tr("Текстура"), tr("Влажный край"), tr("Смешивание")].iter().enumerate() {
                        let rect = egui::Rect::from_min_size(egui::pos2(x0, y), Vec2::new(row_w, 24.0));
                        let tool = &self.brushes[self.brush].brush;
                        // У всех однорежимных разделов (россыпь, цвет, зерно, текстура, влажный
                        // край, смешивание) — свой переключатель в строке категории. Выключенный
                        // переключатель раздел не применяет, но его значения остаются.
                        let mix_switch = tool.params.mix.as_ref().is_some_and(|m| !m.smudge && !m.blur_only);
                        let toggle = match i {
                            2 if show_scatter => Some(tool.params.scatter.as_ref().is_some_and(|s| s.on)),
                            3 if show_scatter => Some(tool.params.scatter.as_ref().is_some_and(|s| s.color_on)),
                            4 if show_misc => Some(tool.grain.proc.as_ref().is_some_and(|p| p.on)),
                            5 if show_misc => Some(tool.grain.tex_on && tool.grain.tex != TexChoice::None),
                            6 if show_wet => Some(tool.params.wet.as_ref().is_some_and(|w| w.on)),
                            7 if mix_switch => Some(tool.params.mix.as_ref().is_some_and(|m| m.on)),
                            _ => None,
                        };
                        let (resp, new_toggle) = sai_ui::side_tab_button_rect(ui, rect, name, tab == i as u8, toggle);
                        if let Some(on) = new_toggle {
                            let tool = &mut self.brushes[self.brush].brush;
                            match i {
                                2 => match tool.params.scatter.as_mut() {
                                    Some(sc) => sc.on = on,
                                    None if on => tool.params.scatter = Some(paint_core::scatter::ScatterParams::default()),
                                    None => {}
                                },
                                // «Цвет» — цветовые разбросы россыпи: без включённой россыпи они
                                // не работают, поэтому включение цвета включает и россыпь
                                3 => match tool.params.scatter.as_mut() {
                                    Some(sc) => {
                                        sc.color_on = on;
                                        if on {
                                            sc.on = true;
                                        }
                                    }
                                    None if on => tool.params.scatter = Some(paint_core::scatter::ScatterParams::default()),
                                    None => {}
                                },
                                4 => match tool.grain.proc.as_mut() {
                                    Some(pg) => pg.on = on,
                                    None if on => tool.grain.proc = Some(paint_core::grain::ProcGrain::default()),
                                    None => {}
                                },
                                5 => {
                                    if on {
                                        tool.grain.tex_on = true;
                                        // текстура ещё не выбрана — берём «холст», чтобы переключатель
                                        // сразу давал видимый результат
                                        if tool.grain.tex == TexChoice::None {
                                            tool.grain.tex = TexChoice::Canvas;
                                        }
                                    } else {
                                        tool.grain.tex_on = false;
                                    }
                                }
                                6 => match tool.params.wet.as_mut() {
                                    Some(w) => w.on = on,
                                    None if on => tool.params.wet = Some(paint_core::wetedge::WetEdge::default()),
                                    None => {}
                                },
                                7 => {
                                    if let Some(m) = tool.params.mix.as_mut() {
                                        m.on = on;
                                    }
                                }
                                _ => {}
                            }
                        } else if resp.clicked() {
                            tab = i as u8;
                        }
                        y += 24.0 + gap;
                    }
                    self.bp_tab = tab;
                    ui.advance_cursor_after_rect(egui::Rect::from_min_size(
                        egui::pos2(x0, ui.max_rect().top()),
                        Vec2::new(row_w, y - gap - ui.max_rect().top()),
                    ));
                },
            );
            let side_right = side.response.rect.right();
            // разделитель рисуем после раскладки — на всю высоту окна (см. ниже)
            divider_x = side_right + Self::BP_SIDEBAR_GAP * 0.5;
            ui.add_space(Self::BP_SIDEBAR_GAP);
            let tab = self.bp_tab;
            ui.allocate_ui_with_layout(
                Vec2::new(content_w, h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
        // возвращаем обычные отступы строк: сброс выше нужен был только колонке категорий
        // по вертикали держим не меньше 5 pt — иначе подписи и поля слипаются
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 5.0);
        ui.set_min_width(content_w);
        ui.set_max_width(content_w);
        // полоса прокрутки — в отдельной колонке у правого края, содержимое уже на её ширину
        sai_ui::solid_scroll_for(ui);
        let panel_w = (content_w - sai_ui::SOLID_SCROLL_W).max(120.0);
        let right_w = (panel_w * 0.50).max(80.0);
        let lw = (panel_w - right_w - 8.0).max(64.0);
        let w = right_w;
        let section_strength_w = ((panel_w - 30.0) * 0.30).max(56.0);
        let button_w = (section_strength_w * 0.50).max(30.0);
        let tool = &mut self.brushes[self.brush].brush;
        let (brush, grain, dyns, dyn_plugin, anti_hook) = (&mut tool.params, &mut tool.grain, &mut tool.dynamics, &mut tool.dyn_plugin, &mut tool.anti_hook);
        // проценты и масштаб 10–500 % — полоской, как в SAI
        let pct_bar = |ui: &mut egui::Ui, label: &str, v: &mut f32, on: bool| {
            // Строку не выключаем целиком: рамка полоски должна оставаться того же
            // цвета, что у активных полей; сам `bar` рисует значение приглушённо.
            sai_ui::row_two(ui, label, lw, 0.0, w, true, |_ui| {}, |ui| {
                let mut x = *v * 100.0;
                let text = format!("{:.0}", x);
                if sai_ui::bar(ui, &mut x, 0.0, 100.0, text, w, on).changed() {
                    *v = (x.round() / 100.0).clamp(0.0, 1.0);
                }
            });
        };
        let scale_bar = |ui: &mut egui::Ui, label: &str, v: &mut u16, on: bool| {
            // как «缩放比例» в SAI 2: подпись слева, дорожка — в правой колонке
            let mut x = *v as f32;
            let text = format!("{}%", *v);
            if sai_ui::row_nav(ui, label, lw, w, on, &mut x, 10.0, 500.0, text) {
                *v = x.round().clamp(10.0, 500.0) as u16;
            }
        };
        let out = egui::ScrollArea::vertical()
            .id_salt(("brush_params_scroll", tab))
            .drag_to_scroll(false)
            .auto_shrink([false, false])
            .max_height(h)
            .show(ui, |ui| {
        match tab {
        // «Базовые параметры» (基础参数): отпечаток, его форма и универсальные «渗化»/«杂色».
        0 => {
        if show_form_tex {
        // Верх панели — сетка миниатюр: форма отпечатка выбирается щелчком по картинке.
        // Первая клетка — круг (`tip = None`), дальше все картинки из `tips`.
        let mut pick: Option<Option<String>> = None;
        {
            let cur = grain.tip.clone();
            let gap = 6.0_f32;
            let cols = 5usize;
            // ширина сетки = ширине строк ниже: правый край по той же линии, что комбобокс
            // и полосы (`row_two` держит их правый край на `panel_w - 8`); без floor,
            // чтобы не оставалось щели справа от последней клетки
            let cell = ((panel_w - 8.0 - gap * (cols as f32 - 1.0)) / cols as f32).max(24.0);
            let total = tip_names.len() + 1;
            let tip_tex = &mut self.tip_grid_tex;
            for row in 0..total.div_ceil(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for col in 0..cols {
                        let idx = row * cols + col;
                        if idx >= total {
                            break;
                        }
                        let name: &str = if idx == 0 { "" } else { tip_names[idx - 1].as_str() };
                        let selected = cur.as_deref().unwrap_or("") == name;
                        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(cell), egui::Sense::click());
                        let tex = tip_tex.entry(name.to_string()).or_insert_with(|| {
                            ui.ctx().load_texture(format!("tipgrid:{name}"), tip_grid_image(name), egui::TextureOptions::LINEAR)
                        });
                        let p = ui.painter();
                        p.rect_filled(rect, 0.0, Color32::WHITE);
                        let ts = tex.size_vec2();
                        let k = ((cell - 10.0) / ts.x.max(1.0)).min((cell - 10.0) / ts.y.max(1.0));
                        let dst = egui::Rect::from_center_size(rect.center(), ts * k);
                        p.image(tex.id(), dst, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
                        if selected {
                            p.rect_stroke(rect.shrink(1.0), 0.0, egui::Stroke::new(2.0_f32, Color32::from_rgb(70, 120, 235)));
                        } else {
                            p.rect_stroke(rect.shrink(0.5), 0.0, egui::Stroke::new(1.0_f32, sai_ui::gray(200)));
                        }
                        let resp = resp.on_hover_text(if name.is_empty() { tr("Круг") } else { name });
                        if resp.clicked() {
                            pick = Some(if name.is_empty() { None } else { Some(name.to_string()) });
                        }
                    }
                });
            }
        }
        if let Some(t) = pick {
            grain.tip = t;
        }
            sai_ui::row_two(ui, tr("Отпечаток"), lw, 0.0, w, true, |_ui| {}, |ui| {
                let round = tr("[ Круг ]");
                let tip_combo = egui::ComboBox::from_id_salt("tip").selected_text(grain.tip.clone().unwrap_or_else(|| round.to_string())).width(w).height(400.0).icon(sai_ui::no_combo_icon).show_ui(ui, |ui| {
                    if ui.selectable_label(grain.tip.is_none(), round).clicked() {
                        grain.tip = None;
                    }
                    for n in &tip_names {
                        if ui.selectable_label(grain.tip.as_deref() == Some(n), n).clicked() {
                            grain.tip = Some(n.clone());
                        }
                    }
                    ui.separator();
                    if ui.button(tr("Добавить картинку…")).on_hover_text(tr("PNG, BMP и др.: тёмное на белом или непрозрачное на прозрачном; кисти GIMP .gbr")).clicked() {
                        add_tip = true;
                    }
                });
                sai_ui::combo_arrow_plate(ui, tip_combo.response.rect);
            });
            pct_bar(ui, tr("Округлость"), &mut grain.tip_ratio, true);
            grain.tip_ratio = grain.tip_ratio.max(0.01);
            // «Жесткость»: 0–100 %, как в PhotoCraft; та же полоса с «− / +», что у шага.
            // Двойной щелчок по полосе возвращает максимальную жесткость (1.0).
            sai_ui::row_two(ui, tr("Жесткость"), lw, 0.0, w, true, |_ui| {}, |ui| {
                let mut x = brush.hardness * 100.0;
                let text = format!("{:.0}", x);
                let r = sai_ui::stepper_bar(ui, &mut x, 0.0, 100.0, text, w, true);
                if r.changed {
                    brush.hardness = (x.round() / 100.0).clamp(0.0, 1.0);
                }
                if r.reset {
                    brush.hardness = 1.0;
                }
            });
            // «间距»: шаг отпечатков в долях диаметра. 0 — как в SAI (по образцу);
            // по бокам полосы — «−1» и «+1» (как в SAI), двойной щелчок по полосе — 0.
            // У щетины шаг свой (по толщине волоска) — полоса неактивна.
            let spacing_on = grain.bristle.is_none();
            sai_ui::row_two(ui, tr("Шаг"), lw, 0.0, w, spacing_on, |_ui| {}, |ui| {
                let mut x = brush.spacing * 100.0;
                let text = format!("{:.0}", x);
                let r = sai_ui::stepper_bar(ui, &mut x, 0.0, 300.0, text, w, spacing_on);
                if r.changed {
                    brush.spacing = (x.round() / 100.0).clamp(0.0, 3.0);
                }
                if r.reset {
                    brush.spacing = 0.0;
                }
            });
            sai_ui::row_two(ui, tr("Поворот"), lw, 72.0, button_w, true, |ui| {
                // переключатель — в левой колонке, поле справа короткое, как у SAI 2
                sai_ui::check(ui, &mut grain.tip_follow, tr("随笔画")).on_hover_text(tr("Отпечаток поворачивается по направлению мазка"));
            }, |ui| {
                sai_ui::num(ui, true, |ui| ui.add_sized(
                    Vec2::new(button_w, sai_ui::CTRL_H),
                    egui::DragValue::new(&mut grain.tip_angle).range(-180.0..=180.0).suffix("°").speed(1.0),
                ));
            });
            let cells = grain.tip.as_deref().map_or(0, |n| paint_core::paper::stamps_of(n).len());
            if cells > 1 {
                sai_ui::row(ui, tr("   Набор"), lw, true, |ui| {
                    ui.label(trf("{0} картинок", &[&cells]));
                    sai_ui::check(ui, &mut grain.tip_random, tr("вразнобой")).on_hover_text(tr("Картинки набора сменяются вразнобой, а не по порядку"));
                });
            }
            if grain.bristle.is_some() {
                pct_bar(ui, tr("   Размер волоска"), &mut grain.hair_size, true);
                pct_bar(ui, tr("   Мин. волоска"), &mut grain.hair_min, true);
                pct_bar(ui, tr("   Разброс"), &mut grain.randomize, true);
                sai_ui::row(ui, tr("   Направление"), lw, true, |ui| {
                    let names = [tr("Нет"), tr("Авто"), tr("По перу")];
                    egui::ComboBox::from_id_salt("hairdir").selected_text(names[grain.direction.min(2) as usize]).width(w).show_ui(ui, |ui| {
                        for (i, n) in names.iter().enumerate() {
                            ui.selectable_value(&mut grain.direction, i as u8, *n);
                        }
                    });
                });
            }
            /// «渗化» — универсальный параметр отпечатка: работает со всеми отпечатками (круг,
            // картинка из `tips`). Раскладка как на образце: «副属性» — список узоров
            // `blotmap` (встроенный «渗化» и добавленные пользователем картинки, плюс
            // «添加图案…»), «强度» 0–100 % и «比例» 10–500 % обычной полосой. «杂色» отключён.
            ui.add_space(6.0);
            sai_ui::row_two(ui, tr("副属性"), lw, 0.0, w, true, |_ui| {}, |ui| {
                let cur = grain.blot.clone();
                let shown = cur.clone().unwrap_or_else(|| "渗化".to_string());
                let combo = egui::ComboBox::from_id_salt("blot").selected_text(shown).width(w).height(400.0).icon(sai_ui::no_combo_icon).show_ui(ui, |ui| {
                    if ui.selectable_label(cur.is_none(), "渗化").clicked() {
                        grain.blot = None;
                    }
                    for n in &blot_names {
                        if n == "渗化" {
                            continue;
                        }
                        if ui.selectable_label(cur.as_deref() == Some(n), n).clicked() {
                            grain.blot = Some(n.clone());
                        }
                    }
                    ui.separator();
                    if ui.button(tr("添加图案…")).on_hover_text(tr("PNG, BMP 等图片：亮处更易削减覆盖，暗处不减；透明按白色处理")).clicked() {
                        add_blot = true;
                    }
                });
                sai_ui::combo_arrow_plate(ui, combo.response.rect);
            });
            sai_ui::row_two(ui, tr("强度"), lw, 0.0, w, true, |_ui| {}, |ui| {
                let mut x = (grain.blot_strength * 100.0).round();
                let text = format!("{:.0}", x);
                let r = sai_ui::stepper_bar(ui, &mut x, 0.0, 100.0, text, w, true);
                if r.changed {
                    grain.blot_strength = (x.round() / 100.0).clamp(0.0, 1.0);
                }
                if r.reset {
                    grain.blot_strength = 0.0;
                }
            });
            // «比例» — обычная полоса, как «粗细»: число справа, без «%»
            sai_ui::row_two(ui, tr("比例"), lw, 0.0, w, true, |_ui| {}, |ui| {
                let mut x = grain.blot_scale as f32;
                let text = format!("{:.0}", x);
                if sai_ui::bar(ui, &mut x, 10.0, 500.0, text, w, true).changed() {
                    grain.blot_scale = x.round().clamp(10.0, 500.0) as u16;
                }
            });
            // вертикально, слева, без лишнего отступа
            sai_ui::check(ui, &mut grain.form_flip_density, tr("翻转浓淡"));
            sai_ui::check(ui, &mut grain.form_flip_alpha, tr("翻转透明色的浓淡"));
            sai_ui::check(ui, &mut grain.form_sharpen, tr("锐化"));
        } else {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr("Для этого инструмента нет параметров")).size(12.0).color(sai_ui::dim()));
        }
        }
        // «Управление формой» (形态控制): угол, россыпь, динамика и отклик на нажим.
        1 => {
        // «Угол» (角度): отдельная малая группа — поворот отпечатка (тот же, что в «Базовых
        // параметрах») и углы россыпи, вынесенные из «Россыпи».
        if show_misc {
        if sai_ui::section_open(ui, "sec_angle_sai2", tr("Угол")) {
            sai_ui::row_two(ui, tr("Поворот"), lw, 72.0, button_w, true, |ui| {
                // копия строки «旋转» из «基础参数»: та же пара grain.tip_follow / grain.tip_angle
                sai_ui::check(ui, &mut grain.tip_follow, tr("随笔画")).on_hover_text(tr("Отпечаток поворачивается по направлению мазка"));
            }, |ui| {
                sai_ui::num(ui, true, |ui| ui.add_sized(
                    Vec2::new(button_w, sai_ui::CTRL_H),
                    egui::DragValue::new(&mut grain.tip_angle).range(-180.0..=180.0).suffix("°").speed(1.0),
                ));
            });
            sai_ui::row(ui, tr("Дрожание угла"), lw, true, |ui| {
                let mut deg = grain.tip_angle_jitter;
                let text = format!("{:.0}°", deg);
                if sai_ui::bar(ui, &mut deg, 0.0, 360.0, text, w, true).changed() {
                    grain.tip_angle_jitter = deg.round().clamp(0.0, 360.0);
                }
            });
            if let Some(sc) = brush.scatter.as_mut() {
                use paint_core::scatter::AngleControl;
                sai_ui::row(ui, tr("Угол по"), lw, true, |ui| {
                    let names = [(AngleControl::None, tr("Нет")), (AngleControl::Auto, tr("Авто")), (AngleControl::Direction, tr("Направление пера"))];
                    let shown = names.iter().find(|(a, _)| *a == sc.angle_control).map_or("", |(_, n)| n);
                    egui::ComboBox::from_id_salt("scat_angle_ctl").selected_text(shown).width(w).show_ui(ui, |ui| {
                        for (a, n) in names {
                            ui.selectable_value(&mut sc.angle_control, a, n);
                        }
                    });
                });
                sai_ui::row(ui, tr("Угол"), lw, true, |ui| {
                    let mut d = sc.angle.to_degrees();
                    let text = format!("{:+.0}°", d);
                    if sai_ui::bar(ui, &mut d, -180.0, 180.0, text, w, true).changed() {
                        sc.angle = d.round().to_radians();
                    }
                });
                sai_ui::row(ui, tr("Разброс угла"), lw, true, |ui| {
                    let mut x = sc.angle_jitter * 100.0;
                    let text = format!("{:.0}%", x);
                    if sai_ui::bar(ui, &mut x, 0.0, 100.0, text, w, true).changed() {
                        sc.angle_jitter = (x.round() / 100.0).clamp(0.0, 1.0);
                    }
                });
            }
        }
        }
        if show_misc {
        if sai_ui::section(ui, "sec_dyn", tr("Динамика")) {
            use paint_core::dynamics::{DynInput, DynOutput, Dynamic};
            let input_name = |i: DynInput| match i {
                DynInput::Pressure => tr("Нажим"),
                DynInput::Speed => tr("Скорость"),
                DynInput::Direction => tr("Направление"),
                DynInput::Distance => tr("Путь"),
                DynInput::Random => tr("Случайно"),
                DynInput::Tilt => tr("Наклон пера"),
                DynInput::TiltDirection => tr("Куда наклонено перо"),
                DynInput::Rotation => tr("Поворот пера"),
            };
            let output_name = |o: DynOutput| match o {
                DynOutput::Size => tr("Размер"),
                DynOutput::Density => tr("Плотность"),
                DynOutput::Angle => tr("Поворот"),
                DynOutput::Ratio => tr("Толщина"),
                DynOutput::Scatter => tr("Разброс"),
            };
            let mut remove = None;
            for (n, d) in dyns.iter_mut().enumerate() {
                ui.push_id(("dyn", n), |ui| {
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("in").selected_text(input_name(d.input)).width(w * 0.45).show_ui(ui, |ui| {
                            for i in DynInput::ALL {
                                if ui.selectable_label(d.input == i, input_name(i)).clicked() && d.input != i {
                                    d.input = i;
                                    d.scale = i.default_scale();
                                }
                            }
                        });
                        ui.label("→");
                        egui::ComboBox::from_id_salt("out").selected_text(output_name(d.output)).width(w * 0.45).show_ui(ui, |ui| {
                            for o in DynOutput::ALL {
                                ui.selectable_value(&mut d.output, o, output_name(o));
                            }
                        });
                        if ui.small_button("×").on_hover_text(tr("Удалить связь")).clicked() {
                            remove = Some(n);
                        }
                    });
                    if matches!(d.input, DynInput::Speed | DynInput::Distance) {
                        sai_ui::row(ui, tr("   Масштаб"), lw, true, |ui| {
                            ui.add(egui::DragValue::new(&mut d.scale).range(1.0..=100_000.0).suffix(" px").speed(1.0));
                        });
                    }
                    sai_ui::points_editor(ui, &mut d.curve, w + lw - 8.0, 56.0);
                    ui.add_space(4.0);
                });
            }
            if let Some(n) = remove {
                dyns.remove(n);
            }
            if dyns.len() < 32 && ui.button(tr("+ Связь «вход → кривая → параметр»")).clicked() {
                dyns.push(Dynamic::new(DynInput::Pressure, DynOutput::Size));
            }
            if !plugin_dyns.is_empty() || dyn_plugin.is_some() {
                sai_ui::row(ui, tr("   Из плагина"), lw, true, |ui| {
                    let none = tr("[ Нет ]");
                    let shown = dyn_plugin.as_ref().map(|s| plugin_dyns.iter().find(|(k, _)| k == s).map_or_else(|| s.clone(), |(_, l)| l.clone())).unwrap_or_else(|| none.to_string());
                    egui::ComboBox::from_id_salt("dynplug").selected_text(shown).width(w).show_ui(ui, |ui| {
                        if ui.selectable_label(dyn_plugin.is_none(), none).clicked() {
                            *dyn_plugin = None;
                        }
                        for (k, l) in &plugin_dyns {
                            if ui.selectable_label(dyn_plugin.as_deref() == Some(k), l).clicked() {
                                *dyn_plugin = Some(k.clone());
                            }
                        }
                    });
                });
            }
        }
        // «Разное»: справа — вернуть запомненные и запомнить настройки (значки, как в SAI 2)
        if show_misc {
        let misc_open = sai_ui::section_row_open(ui, "sec_misc_sai2", true, |ui| {
            ui.label(egui::RichText::new(tr("Разное")).size(12.0).color(sai_ui::header()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if sai_ui::icon_button(ui, Vec2::splat(18.0), false, true, tr("Запомнить настройки"), |p, r, c| sai_ui::glyph(p, r, c, "save")).clicked() {
                    misc_act = Some(GridAction::Reserve);
                }
                if sai_ui::icon_button(ui, Vec2::splat(18.0), false, true, tr("Вернуть запомненные"), |p, r, c| sai_ui::glyph(p, r, c, "undo")).clicked() {
                    misc_act = Some(GridAction::Restore);
                }
            });
        });
        if misc_open {
            // Порядок как в SAI 2: «其他» — Sharpness, Amplify, две галочки, затем три полосы
            // «笔压 硬~软» (100 — линейно, больше 100 — мягче; у SAI бывает 160).
            sai_ui::row(ui, tr("   锐化"), lw, true, |ui| {
                let mut v = brush.sharpness * 100.0;
                let text = format!("{:.0}", v);
                if sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, true).changed() {
                    brush.sharpness = (v.round() / 100.0).clamp(0.0, 1.0);
                }
            });
            sai_ui::row(ui, tr("   浓度增幅"), lw, true, |ui| {
                let mut v = brush.amplify * 100.0;
                let text = format!("{:.0}", v);
                if sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, true).changed() {
                    brush.amplify = (v.round() / 100.0).clamp(0.0, 1.0);
                }
            });
            sai_ui::check(ui, &mut brush.density_fix_off, tr("禁用浓度调节修正"));
            let flat = grain.tip_ratio < 0.99 || grain.bristle.is_some();
            sai_ui::check_enabled(ui, flat, &mut brush.flat_ripple, tr("减少扁平画笔的波纹"));
            ui.separator();
            for (label, field) in [(tr("笔压 硬~软 - 画笔大小"), &mut brush.pressure_size), (tr("笔压 硬~软 - 画笔浓度"), &mut brush.pressure_density)] {
                let mut v = *field * 100.0;
                let text = format!("{:.0}", v);
                if sai_ui::nav_slider(ui, label, &mut v, 0.0, 200.0, text, ui.available_width()).changed() {
                    *field = (v.round() / 100.0).clamp(0.0, 2.0);
                }
            }
            if let Some(mix) = brush.mix.as_mut() {
                let label = tr("笔压 硬~软 - 混色");
                let mut v = mix.pressure_blending * 100.0;
                let text = format!("{:.0}", v);
                if sai_ui::nav_slider(ui, label, &mut v, 0.0, 200.0, text, ui.available_width()).changed() {
                    mix.pressure_blending = (v.round() / 100.0).clamp(0.0, 2.0);
                }
            }
            ui.checkbox(&mut brush.ver1_density, tr("Нажим на плотность как в версии 1"));
            sai_ui::row(ui, tr("   Срезать крючки"), lw, true, |ui| {
                let mut v = *anti_hook;
                let text = if v > 0.0 { format!("{v:.0} px") } else { tr("нет").to_string() };
                if sai_ui::bar(ui, &mut v, 0.0, 30.0, text, w, true).on_hover_text(tr("Длина загибов на концах мазка, которые срезаются (точки экрана)")).changed() {
                    *anti_hook = v.round().clamp(0.0, 30.0);
                }
            });
        }
        }
        } else if !show_misc {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr("Для этого инструмента нет параметров")).size(12.0).color(sai_ui::dim()));
        }
        }
        // «Россыпь» (散布): отдельная категория — параметры россыпи; переключатель
        // включения вынесен в левую колонку к кнопке категории.
        2 => {
        if show_scatter {
            if let Some(sc) = brush.scatter.as_mut() {
                scatter_panel(ui, sc, lw, w);
            } else {
                // выключена — показываем значения по умолчанию; правка сама включает россыпь
                let mut tmp = paint_core::scatter::ScatterParams::default();
                let before = tmp;
                scatter_panel(ui, &mut tmp, lw, w);
                if tmp != before {
                    brush.scatter = Some(tmp);
                }
            }
        } else {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr("Для этого инструмента нет параметров")).size(12.0).color(sai_ui::dim()));
        }
        }
        // «Цвет» (颜色): цветовые разбросы россыпи.
        3 => {
        if show_scatter {
            if let Some(sc) = brush.scatter.as_mut() {
                scatter_color_panel(ui, sc, lw, w);
            } else {
                // панель не пустая и без включённой россыпи; правка сама включает россыпь
                let mut tmp = paint_core::scatter::ScatterParams::default();
                let before = tmp;
                scatter_color_panel(ui, &mut tmp, lw, w);
                if tmp != before {
                    brush.scatter = Some(tmp);
                }
            }
        } else {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr("Для этого инструмента нет параметров")).size(12.0).color(sai_ui::dim()));
        }
        }
        // «Зерно» (颗粒): отдельная категория; переключатель включения вынесен в левую
        // колонку к кнопке категории, здесь — только параметры зерна.
        4 => {
        if show_misc {
            let had = grain.proc.is_some();
            let mut tmp = grain.proc.clone().unwrap_or_default();
            let before = tmp.clone();
            {
                let pg = &mut tmp;
                use paint_core::grain::GrainControl;
                let grain_bar = |ui: &mut egui::Ui, label: &'static str, v: &mut f32, lo: f32, hi: f32| {
                    sai_ui::row(ui, tr(label), lw, true, |ui| {
                        let mut x = *v;
                        let text = format!("{:.0}%", x);
                        if sai_ui::bar(ui, &mut x, lo, hi, text, w, true).changed() {
                            *v = x.round().clamp(lo, hi);
                        }
                    });
                };
                let control_name = |c: GrainControl| match c {
                    GrainControl::Off => tr("Нет"),
                    GrainControl::Pressure => tr("Нажим"),
                    GrainControl::Direction => tr("Направление"),
                    GrainControl::Tilt => tr("Наклон пера"),
                    GrainControl::Rotation => tr("Поворот пера"),
                };
                let grain_ctl = |ui: &mut egui::Ui, label: &'static str, id: &'static str, c: &mut GrainControl| {
                    sai_ui::row(ui, tr(label), lw, true, |ui| {
                        egui::ComboBox::from_id_salt(id).selected_text(control_name(*c)).width(w).show_ui(ui, |ui| {
                            for opt in GrainControl::ALL {
                                ui.selectable_value(c, opt, control_name(opt));
                            }
                        });
                    });
                };
                grain_bar(ui, "Плотность зерна", &mut pg.density, 0.0, 100.0);
                grain_bar(ui, "Размер зерна", &mut pg.size, 1.0, 300.0);
                grain_bar(ui, "Разброс размера", &mut pg.size_jitter, 0.0, 100.0);
                grain_bar(ui, "Разброс плотности", &mut pg.density_jitter, 0.0, 100.0);
                grain_bar(ui, "Разброс яркости", &mut pg.brightness_jitter, 0.0, 100.0);
                grain_bar(ui, "Разброс потока", &mut pg.flow_jitter, 0.0, 100.0);
                grain_ctl(ui, "Контроль плотности", "grain_ctl", &mut pg.control);
                grain_ctl(ui, "Контроль яркости", "grain_bctl", &mut pg.brightness_control);
                grain_ctl(ui, "Контроль потока", "grain_fctl", &mut pg.flow_control);
            }
            // при выключенном зерне правка любого параметра сама включает его
            if had || tmp != before {
                grain.proc = Some(tmp);
            }
        } else {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr("Для этого инструмента нет параметров")).size(12.0).color(sai_ui::dim()));
        }
        }
        // «Текстура» (纹理): отдельная категория — выбор текстуры, сила, масштаб,
// качество, поворот и флаги (поля хранятся в grain: tex, tex_strength, tex_scale, ...).
        5 => {
        if show_misc {
        let (none, canvas, paper) = (tr("无纹理"), tr("画布"), tr("[ Бумага слоя ]"));
        let tex_open = sai_ui::section_row_open(ui, "sec_tex_sai2", true, |ui| {
            let shown = match &grain.tex {
                TexChoice::None => none.to_string(),
                TexChoice::Canvas => canvas.to_string(),
                TexChoice::Paper => paper.to_string(),
                TexChoice::File(n) => n.clone(),
            };
            // 7:3: слева выбор текстуры, справа «强度».
            let left_w = ((panel_w - 30.0) * 0.70 - 8.0).max(56.0);
            let tex_on = grain.tex != TexChoice::None;
            sai_ui::row_split(ui, left_w, section_strength_w,
                |ui| {
                    let tex_combo = egui::ComboBox::from_id_salt("btex").selected_text(shown).width(left_w).height(400.0).icon(sai_ui::no_combo_icon).show_ui(ui, |ui| {
                        if ui.selectable_label(grain.tex == TexChoice::None, none).clicked() {
                            grain.tex = TexChoice::None;
                        }
                        if ui.selectable_label(grain.tex == TexChoice::Canvas, canvas).clicked() {
                            grain.tex = TexChoice::Canvas;
                        }
                        if ui.selectable_label(grain.tex == TexChoice::Paper, paper).clicked() {
                            grain.tex = TexChoice::Paper;
                        }
                        ui.separator();
                        for n in &tex_names {
                            let sel = matches!(&grain.tex, TexChoice::File(f) if f == n);
                            if ui.selectable_label(sel, n).clicked() {
                                grain.tex = TexChoice::File(n.clone());
                            }
                        }
                    });
                    sai_ui::combo_arrow_plate(ui, tex_combo.response.rect);
                },
                |ui| {
                    let on = tex_on;
                    let mut v = (grain.tex_strength * 100.0).round();
                    if sai_ui::labeled_num(ui, tr("强度"), &mut v, 0.0, 100.0, section_strength_w, on).on_hover_text(tr("Сила текстуры")).changed() {
                        grain.tex_strength = v / 100.0;
                    }
                });
        });
        if tex_open {
            let on = grain.tex != TexChoice::None;
            // сила уже в шапке «画布»; отдельной строки силы нет
            sai_ui::check_enabled(ui, on, &mut grain.by_min_density, tr("Зависит от мин. плотн."))
                .on_hover_text(tr("Как «Affect by MinDens» в SAI: у тонкой кисти и при слабом нажиме текстура слабее"));
            // у бумаги слоя масштаб свой — из слоя
            let file = matches!(grain.tex, TexChoice::File(_) | TexChoice::Canvas);
            scale_bar(ui, tr("Масштаб текстуры"), &mut grain.tex_scale, file);
            pct_bar(ui, tr("Качество текстуры"), &mut grain.tex_quality, on);
            sai_ui::check(ui, &mut grain.tex_flip_density, tr("翻转浓淡"));
            sai_ui::check(ui, &mut grain.tex_flip_alpha, tr("翻转透明色的浓淡"));
            sai_ui::row(ui, tr("Поворот текстуры"), lw, file, |ui| {
                let mut deg = grain.tex_rotate;
                if sai_ui::num(ui, file, |ui| ui.add_sized(Vec2::new(w, sai_ui::CTRL_H), egui::DragValue::new(&mut deg).range(0.0..=360.0).speed(1.0).suffix("°"))).changed() {
                    grain.tex_rotate = deg;
                }
            });
        }
        } else {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr("Для этого инструмента нет параметров")).size(12.0).color(sai_ui::dim()));
        }
        }
        // «Влажный край» (湿边): отдельная категория; переключатель включения — в левой
        // колонке у кнопки категории, здесь — только параметры края.
        6 => {
        if show_wet {
            let had = brush.wet.is_some();
            let mut tmp = brush.wet.unwrap_or_default();
            let before = tmp;
            {
                let wet = &mut tmp;
                // ProCraft-пул + полоса кромки: ширина задаёт её толщину (0 → 3 px, 500 % → 10 px)
                sai_ui::row(ui, tr("Ширина"), lw, true, |ui| {
                    let mut x = wet.width * 100.0;
                    let text = format!("{:.0}%", x);
                    if sai_ui::bar(ui, &mut x, 0.0, 500.0, text, w, true).changed() {
                        wet.width = (x.round() / 100.0).clamp(0.0, 5.0);
                    }
                });
                // сила пула (0…200 %, 100 % = полный пул ProCraft)
                sai_ui::row(ui, tr("Сила"), lw, true, |ui| {
                    let mut x = wet.strength * 100.0;
                    let text = format!("{:.0}%", x);
                    if sai_ui::bar(ui, &mut x, 0.0, 200.0, text, w, true).changed() {
                        wet.strength = (x.round() / 100.0).clamp(0.0, 2.0);
                    }
                });
                // «Затемнение»: кромка темнее тона краски (C3 weFilterColor)
                sai_ui::row(ui, tr("Затемнение"), lw, true, |ui| {
                    let mut x = wet.darken * 100.0;
                    let text = format!("{:.0}%", x);
                    if sai_ui::bar(ui, &mut x, 0.0, 100.0, text, w, true).changed() {
                        wet.darken = (x.round() / 100.0).clamp(0.0, 1.0);
                    }
                });
                // «Насыщенность +»: кромка насыщеннее тона краски
                sai_ui::row(ui, tr("Насыщенность:"), lw, true, |ui| {
                    let mut x = wet.saturation * 100.0;
                    let text = format!("{:.0}%", x);
                    if sai_ui::bar(ui, &mut x, 0.0, 100.0, text, w, true).changed() {
                        wet.saturation = (x.round() / 100.0).clamp(0.0, 1.0);
                    }
                });
            }
            // при выключенном влажном крае правка любого параметра сама включает его
            if had || tmp != before {
                brush.wet = Some(tmp);
            }
        } else {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr("Для этого инструмента нет параметров")).size(12.0).color(sai_ui::dim()));
        }
        }
        // «Смешивание» (混色): режим смешивания и нажим размытия.
        _ => {
        let mut any = false;
        if let Some(mix) = brush.mix.as_mut() {
            if !mix.smudge && !mix.blur_only {
                any = true;
                let open = sai_ui::section_row_open(ui, "sec_mix_group", true, |ui| {
                    ui.label(tr("Смешивание"));
                });
                if open {
                    // Те же три полосы, что и на левой панели, и то же правило: при
                    // выключенном разделе «Смешивание» показывается 0, сохранённое значение
                    // не стирается, а потянутая полоса сразу включает раздел. Обе панели
                    // читают/пишут одни и те же поля `mix` — синхронизация без копий.
                    let mut blend_press = mix.blend_by_pressure;
                    sai_ui::row_two(
                        ui,
                        tr("Смешивание"),
                        lw,
                        16.0,
                        w,
                        true,
                        |ui| {
                            if sai_ui::toggle_box(ui, blend_press, true, tr("Нажим на смешивание"), |p, r, c| sai_ui::glyph(p, r, c, "p")).clicked() {
                                blend_press = !blend_press;
                            }
                        },
                        |ui| {
                            let mut t = if mix.on { mix.blending * 100.0 } else { 0.0 };
                            let text = format!("{:.0}", t);
                            if sai_ui::bar(ui, &mut t, 0.0, 100.0, text, w, true).changed() {
                                let v = (t.round() / 100.0).clamp(0.0, 1.0);
                                mix.blending = v;
                                if v > 0.0 {
                                    mix.on = true;
                                }
                            }
                        },
                    );
                    mix.blend_by_pressure = blend_press;
                    let pct = |ui: &mut egui::Ui, label: &str, v: &mut f32| {
                        sai_ui::row_two(ui, label, lw, 0.0, w, true, |_ui| {}, |ui| {
                            let mut t = *v * 100.0;
                            let text = format!("{:.0}", t);
                            if sai_ui::bar(ui, &mut t, 0.0, 100.0, text, w, true).changed() {
                                *v = (t.round() / 100.0).clamp(0.0, 1.0);
                            }
                        });
                    };
                    pct(ui, tr("Разбавление"), &mut mix.dilution);
                    pct(ui, tr("Стойкость"), &mut mix.persistence);
                    // «Режим смешивания»: 1 — SAI (как было), 2 — «小p» (PhotoCraft 混合 v1)
                    sai_ui::row_two(ui, tr("Режим смешивания"), lw, 0.0, w, true, |_ui| {}, |ui| {
                        ui.spacing_mut().item_spacing.x = 1.0;
                        let bw = (w - 1.0) / 2.0;
                        if sai_ui::tab_button(ui, "1 sai", mix.mode == paint_core::mix::MixMode::Sai, bw)
                            .on_hover_text(tr("Режим смешивания SAI"))
                            .clicked()
                        {
                            mix.mode = paint_core::mix::MixMode::Sai;
                        }
                        if sai_ui::tab_button(ui, "2 小p", mix.mode == paint_core::mix::MixMode::Xiaop, bw)
                            .on_hover_text(tr("Режим смешивания 小p (PhotoCraft 混合 v1)"))
                            .clicked()
                        {
                            mix.mode = paint_core::mix::MixMode::Xiaop;
                        }
                    });
                    // «模糊笔压» с переключателем «p»: порог размытия зависит от нажима
                    let blur_on = mix.blur_by_pressure;
                    let mut blur_press = mix.blur_by_pressure;
                    sai_ui::row_two(
                        ui,
                        tr("Порог размыт."),
                        lw,
                        16.0,
                        w,
                        true,
                        |ui| {
                            if sai_ui::toggle_box(ui, blur_press, true, tr("Нажим на размытие"), |p, r, c| sai_ui::glyph(p, r, c, "p")).clicked() {
                                blur_press = !blur_press;
                            }
                        },
                        |ui| {
                            let mut t = mix.blur_pressure * 100.0;
                            let text = format!("{:.0}%", t);
                            if sai_ui::bar(ui, &mut t, 0.0, 100.0, text, w, blur_on).changed() {
                                mix.blur_pressure = (t.round() / 100.0).clamp(0.0, 1.0);
                            }
                        },
                    );
                    mix.blur_by_pressure = blur_press;
                }
            }
        }
        if !any {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(tr("Для этого инструмента нет параметров")).size(12.0).color(sai_ui::dim()));
        }
        }
        }
            });
        // сколько занимает сам список — по нему окно подгоняет высоту
        self.bp_content_h = out.content_size.y;
        self.bp_content_tab = self.bp_tab;
                },
            );
        });
        self.bp_cur = h;
        // тяга высоты: тянем вниз-вверх за полоску под содержимым, как за нижнюю кромку
        let mut drag_dy = 0.0_f32;
        let mut height_done = false;
        ui.horizontal(|ui| {
            let (_, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width().max(8.0), 8.0), egui::Sense::drag());
            let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeVertical);
            if resp.dragged() {
                drag_dy += resp.drag_delta().y;
            }
            if resp.drag_stopped() {
                height_done = true;
            }
        });
        if drag_dy != 0.0 {
            // отсчёт от фактической высоты этого кадра: если сохранённое значение
            // упиралось в предел по размеру экрана, тяга не будет «мёртвой»
            let base = self.bp_cur.max(160.0);
            self.bp_h = Some((base + drag_dy).clamp(160.0, list_cap));
            ui.ctx().request_repaint();
        }
        if height_done {
            self.save_settings();
        }
        // низ разделителя — ровно нижний край светлого тела (без выхода за рамку окна)
        let divider_bottom = ui.min_rect().bottom();
        let ppp = ui.ctx().pixels_per_point().max(1.0);
        let x_px = (divider_x * ppp).floor();
        let top_px = (divider_top * ppp).round();
        let bottom_px = (divider_bottom * ppp).round();
        let line_rect = egui::Rect::from_min_max(
            egui::pos2(x_px / ppp, top_px / ppp),
            egui::pos2((x_px + 1.0) / ppp, bottom_px / ppp),
        );
        // рисуем отдельным painter'ом слоя окна: обычный ui.painter() обрезается
        // верхней границей прокручиваемой области и не доходит до верха белого тела
        ui.ctx()
            .layer_painter(ui.layer_id())
            .rect_filled(line_rect, 0.0, sai_ui::gray(222));
        if let Some(a) = misc_act {
            self.grid_action(self.brush, a);
        }
        if add_tip {
            let dir = self.file.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("x"));
            if !self.native_dialog(files::Ask::Tip, &dir) {
                self.status = String::from(tr("Перетащите картинку в окно с Shift — она станет отпечатком кисти"));
            }
        }
        if add_blot {
            let dir = self.file.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("x"));
            if !self.native_dialog(files::Ask::Blot, &dir) {
                self.status = String::from(tr("无法打开图片选择窗口"));
            }
        }
    }
    fn presets_panel(&mut self, ui: &mut egui::Ui, list_cap: f32) {
        // ширина содержимого фиксируется явно: клетки считаются от постоянной ширины панели
        // кистей, поэтому и окно выходит ровно такой же ширины, независимо от прошлых кадров
        // ширина содержимого берётся из самого окна: поля окна у egui свои, и любая
        // «вычисленная» ширина оставляла справа лишнюю полосу. Так клетки всегда добирают
        // ровно до правого края — отступ слева и справа одинаковый.
        let inner_w = ui.available_width().max(120.0);
        ui.set_min_width(inner_w);
        // выбран другой инструмент — открываем его вкладку: обычные кисти или двоичные
        if self.tab_brush != self.brush {
            self.tab_brush = self.brush;
            if let Some(b) = self.brushes.get(self.brush) {
                // «Свои» — общая категория для всех инструментов: выбранную вручную
                // не сбрасываем при смене кисти.
                if self.presets_ui.tab != 2 {
                    self.presets_ui.tab = b.params.binary as u8;
                }
            }
        }
        // Вкладки «Основные / Двоичные / Свои» — как раньше над сеткой кистей; справа
        // кнопка с ползунками открывает плавающее окно «Параметры кисти».
        let mut pick_tab: Option<u8> = None;
        let mut toggle_params = false;
        // сверху втрое больше воздуха, чем было: вкладки не липнут к палитре цветов
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            // высота вкладок и кнопки — одна; ряд уже сетки и отступает от обоих
            // её краёв одинаково — как вкладки в SAI
            let h = sai_ui::CTRL_H;
            let b = Vec2::splat(h);
            let gap = 4.0;
            let inset = 6.0;
            ui.spacing_mut().item_spacing.x = 0.0;
            let tw = ((inner_w - b.x - gap * 3.0 - inset * 2.0) / 3.0).max(24.0);
            ui.add_space(inset);
            if sai_ui::tab_button(ui, tr("Основные"), self.presets_ui.tab == 0, tw).clicked() {
                pick_tab = Some(0);
            }
            ui.add_space(gap);
            if sai_ui::tab_button(ui, tr("Двоичные"), self.presets_ui.tab == 1, tw).clicked() {
                pick_tab = Some(1);
            }
            ui.add_space(gap);
            if sai_ui::tab_button(ui, tr("Свои"), self.presets_ui.tab == 2, tw).clicked() {
                pick_tab = Some(2);
            }
            ui.add_space(gap);
            if sai_ui::icon_button_dark_round(ui, b, false, true, tr("Параметры кисти"), |p, r, c| sai_ui::glyph(p, r, c, "params")).clicked() {
                toggle_params = true;
            }
            ui.add_space(inset);
        });
        if let Some(t) = pick_tab {
            self.presets_ui.tab = t;
            self.save_settings();
        }
        if toggle_params {
            self.params_open = !self.params_open;
            self.save_settings();
            ui.ctx().request_repaint();
        }
        let binary_tab = self.presets_ui.tab == 1;
        // «Свои» — отдельная категория: там только файлы пользователя, и только она
        // разрешает сохранять, импортировать и выгружать пресеты.
        let custom_tab = self.presets_ui.tab == 2;
        let cell = inner_w / 4.0;
        let selected = self.presets_ui.sel.clone();
        let mut apply: Option<String> = None;
        let mut start_rename: Option<(String, String)> = None;
        let mut builtin_rename = false;
        // панель теперь стоит слева, на месте сетки кистей: высота — ровно три ряда,
        // лишнее прокручивается, чтобы нижние разделы не съезжали
        let auto_h = list_cap.max(60.0);
        let mut measured = 0.0_f32;
        // только id, подписи и значки: сами кисти в кадре не копируются
        let cards: Vec<(String, String, bool, &'static str)> = if custom_tab {
            self.presets
                .items
                .iter()
                .map(|p| (p.id.clone(), p.title(), false, p.brush.icon))
                .collect()
        } else {
            self.presets_ui
                .builtin
                .iter()
                .filter(|p| p.brush.params.binary == binary_tab)
                .map(|p| (p.id.clone(), p.title(), true, p.brush.icon))
                .collect()
        };
        let names = self.presets_ui.names;
        if names {
            // Та же сетка, что у кистей: рамка, клетки 4 в ряд без промежутков, пустые
            // клетки добирают последний ряд. Отрисовка клетки — общая, `sai_ui::tool_cell`,
            // ширина — из той же ширины панели, что у кистей.
            let rows = cards.len().max(1).div_ceil(4);
            let full_h = rows as f32 * 36.0;
            // без собственной прокрутки: панель целиком прокручивается снаружи,
            // иначе у сетки оставался старый сдвиг и первый ряд прятался под вкладками
            let h = full_h.max(36.0);
            egui::Frame::none()
                .stroke(egui::Stroke::new(1.0_f32, sai_ui::border()))
                .fill(sai_ui::gray(255))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    let mut draw = |ui: &mut egui::Ui| {
                        // клетка — ровно как у сетки кистей слева (одна ширина на обе панели)
                        let cw = cell;
                        let cells = cards.len().max(1).div_ceil(4) * 4;
                        for row in 0..cells / 4 {
                            ui.horizontal(|ui| {
                                for slot in row * 4..row * 4 + 4 {
                                    let Some((id, title, builtin, icon)) = cards.get(slot) else {
                                        let _ = sai_ui::tool_cell(ui, Vec2::new(cw, 36.0), false, false, "", "", "", "");
                                        continue;
                                    };
                                    let sel = selected.as_deref() == Some(id.as_str());
                                    let resp = sai_ui::tool_cell(
                                        ui,
                                        Vec2::new(cw, 36.0),
                                        sel,
                                        true,
                                        tr("Щелчок — применить пресет; двойной щелчок по имени — переименовать"),
                                        title,
                                        "",
                                        icon,
                                    );
                                    if resp.clicked() {
                                        apply = Some(id.clone());
                                    }
                                    if resp.double_clicked() {
                                        if *builtin {
                                            builtin_rename = true;
                                        } else {
                                            start_rename = Some((id.clone(), title.clone()));
                                        }
                                    }
                                }
                            });
                        }
                    };
                    let out = ui.allocate_ui_with_layout(Vec2::new(inner_w, h), egui::Layout::top_down(egui::Align::Min), |ui| draw(ui));
                    measured = out.response.rect.height();
                });
            // подсказка «нет своих пресетов» убрана по просьбе — под сеткой сразу кнопки
        } else {
            let mut draw = |ui: &mut egui::Ui| {
                let avail = ui.available_width().max(80.0);
                // полосы образцов: две-три в ряд, чтобы карточка не занимала строку одна
                let cols = ((avail + 6.0) / 140.0).floor().clamp(2.0, 3.0) as usize;
                let w = ((avail - 6.0 * cols.saturating_sub(1) as f32) / cols as f32).max(40.0);
                let h = ((w - 6.0) * 0.25 + 22.0).max(30.0);
                for row in cards.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        for (id, title, builtin, _) in row {
                            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), egui::Sense::click());
                            let sel = selected.as_deref() == Some(id.as_str());
                            let painter = ui.painter_at(rect);
                            painter.rect_filled(rect, 3.0, if sel { sai_ui::select_bg() } else { sai_ui::gray(250) });
                            painter.rect_stroke(rect, 3.0, egui::Stroke::new(1.0_f32, if sel { sai_ui::select_edge() } else { sai_ui::border() }));
                            let img = egui::Rect::from_min_size(rect.min + Vec2::new(3.0, 3.0), Vec2::new(w - 6.0, (w - 6.0) * 0.25));
                            sai_ui::checker(&painter, img, 6.0);
                            let p = self.presets_ui.builtin.iter().find(|p| &p.id == id).or_else(|| self.presets.items.iter().find(|p| &p.id == id));
                            if let Some(t) = p.and_then(|p| preset_texture(&mut self.presets_ui.tex, ui.ctx(), &self.presets, p)) {
                                painter.image(t.id(), img, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)), Color32::WHITE);
                            }
                            sai_ui::fit_text(&painter, egui::Pos2::new(rect.left() + 4.0, img.bottom() + 3.0), egui::Align2::LEFT_TOP, title, (w - 8.0).max(10.0), 10.0, sai_ui::ink());
                            if resp.clicked() {
                                apply = Some(id.clone());
                            }
                            if resp.double_clicked() {
                                if *builtin {
                                    builtin_rename = true;
                                } else {
                                    start_rename = Some((id.clone(), title.clone()));
                                }
                            }
                            let _ = resp.on_hover_text(tr("Щелчок — применить пресет; двойной щелчок по имени — переименовать"));
                        }
                    });
                }
                // подсказка «нет своих пресетов» убрана по просьбе
            };
            let out = egui::ScrollArea::vertical()
                .id_salt("presets_grid")
                .max_height(auto_h)
                .auto_shrink([false, true])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, &mut draw);
            measured = out.inner_rect.height();
        }
        self.presets_ui.cur_h = measured;
        let mut import = false;
        let mut create = false;
        let mut update = false;
        let mut share = false;
        let user_sel = selected.as_ref().is_some_and(|id| self.presets.items.iter().any(|p| &p.id == id));
        ui.horizontal(|ui| {
            let b = Vec2::splat(22.0);
            // Сохранять, импортировать и выгружать можно только в категории «Свои»:
            // встроенные списки остаются только для просмотра и применения.
            let locked = tr("Сохранение, импорт и выгрузка — только в категории «Свои»");
            let import_tip = if custom_tab { tr("Импорт пресета…") } else { locked };
            if sai_ui::icon_button(ui, b, false, custom_tab, import_tip, |p, r, c| sai_ui::glyph(p, r, c, "preset_import")).clicked() {
                import = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // «поделиться» — крайняя справа, после «нового» и «обновить»
                let share_tip = if custom_tab { tr("Экспорт всех пресетов в ZIP…") } else { locked };
                if sai_ui::icon_button(ui, b, false, custom_tab, share_tip, |p, r, c| sai_ui::glyph(p, r, c, "export")).clicked() {
                    share = true;
                }
                // «обновить»: без своего пресета она сохранит новый (имя спросим)
                let tip = if !custom_tab {
                    locked
                } else if user_sel {
                    tr("Обновить пресет")
                } else {
                    tr("Сохранить как новый пресет…")
                };
                if sai_ui::icon_button(ui, b, false, custom_tab, tip, |p, r, c| sai_ui::glyph(p, r, c, "save")).clicked() {
                    update = true;
                }
                let new_tip = if custom_tab { tr("Новый пресет") } else { locked };
                if sai_ui::icon_button(ui, b, false, custom_tab, new_tip, |p, r, c| sai_ui::glyph(p, r, c, "plus")).clicked() {
                    create = true;
                }
            });
        });
        if let Some(id) = apply {
            if let Some(p) = self.selected_preset(&id) {
                self.apply_preset(&p);
                ui.ctx().request_repaint();
            }
        }
        if let Some((id, name)) = start_rename {
            self.presets_ui.rename = Some((id, name));
            ui.ctx().request_repaint();
        }
        if builtin_rename {
            self.status = tr("Встроенный пресет нельзя переименовать").to_string();
            ui.ctx().request_repaint();
        }
        if create {
            self.presets_ui.ask_new = Some(self.brushes[self.brush].full_name());
            ui.ctx().request_repaint();
        }
        if update {
            if user_sel {
                self.update_preset();
            } else {
                // встроенный пресет перезаписать нельзя — предлагаем сохранить свой
                self.presets_ui.ask_new = Some(self.brushes[self.brush].full_name());
            }
            ui.ctx().request_repaint();
        }
        if import {
            let dir = self.presets.dir.join(format!("preset.{}", presets::EXT));
            if !self.native_dialog(files::Ask::ImportPreset, &dir) {
                self.status = tr("Окно выбора файла недоступно").to_string();
            }
        }
        if share {
            self.export_preset_dialog();
        }
    }

    /// Окно ввода имени нового пресета; по умолчанию — имя текущего инструмента.
    fn new_preset_window(&mut self, ctx: &egui::Context) {
        let Some(mut name) = self.presets_ui.ask_new.clone() else { return };
        let mut ok = false;
        let mut cancel = false;
        let mut open = true;
        crate::sai_ui::dialog(tr("Новый пресет"))
            .id(egui::Id::new("preset_new_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr("Имя пресета:"));
                    let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(180.0));
                    if !r.has_focus() && ui.memory(|m| m.focused().is_none()) {
                        r.request_focus();
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        ok = true;
                    }
                });
                ui.horizontal(|ui| {
                    ok |= ui.button(tr("Создать")).clicked();
                });
            });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if ok && !name.trim().is_empty() {
            self.create_preset(name.trim());
            self.presets_ui.ask_new = None;
        } else if cancel {
            self.presets_ui.ask_new = None;
        } else {
            self.presets_ui.ask_new = Some(name);
        }
    }

    /// Окно правки имени своего пресета (двойной щелчок по карточке).
    fn rename_preset_window(&mut self, ctx: &egui::Context) {
        let Some((id, mut name)) = self.presets_ui.rename.clone() else { return };
        let mut ok = false;
        let mut cancel = false;
        let mut open = true;
        crate::sai_ui::dialog(tr("Переименовать"))
            .id(egui::Id::new("preset_rename_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr("Имя пресета:"));
                    let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(180.0));
                    if !r.has_focus() && ui.memory(|m| m.focused().is_none()) {
                        r.request_focus();
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        ok = true;
                    }
                });
                ui.horizontal(|ui| {
                    ok |= ui.button(tr("Переименовать")).clicked();
                });
            });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if ok && !name.trim().is_empty() {
            self.rename_preset(&id, name.trim());
            self.presets_ui.rename = None;
        } else if cancel {
            self.presets_ui.rename = None;
        } else {
            self.presets_ui.rename = Some((id, name));
        }
    }

    fn selected_preset(&self, id: &str) -> Option<presets::Preset> {
        self.presets_ui.builtin.iter().chain(self.presets.items.iter()).find(|p| p.id == id).cloned()
    }

    /// Применить пресет к текущему инструменту сетки: настройки кисти и вид.
    fn apply_preset(&mut self, p: &presets::Preset) {
        let i = self.brush.min(self.brushes.len().saturating_sub(1));
        let (group, key) = {
            let t = &self.brushes[i];
            (t.group, t.key)
        };
        let mut b = p.brush.clone();
        let binary = b.params.binary;
        // имя ячейки — имя пресета: иначе на панели остался бы старый ярлык
        b.custom = Some(p.title());
        let t = &mut self.brushes[i];
        t.brush = b;
        t.group = group;
        t.key = key;
        // взятая из библиотеки кисть заменена — связь с библиотекой больше не верна
        t.lib_id = None;
        self.tool = Tool::Brush;
        self.presets_ui.sel = Some(p.id.clone());
        // из «Своих» не прыгаем на вкладку типа кисти — человек остаётся в своей категории
        if self.presets_ui.tab != 2 {
            self.presets_ui.tab = binary as u8;
        }
        self.grain_names = None;
        self.status = format!("{} {}", tr("Пресет:"), p.title());
        // запомнить выбор на будущий запуск (подсветка карточки и вкладка)
        self.save_settings();
    }

    /// Записать текущие настройки в выбранный свой пресет.
    fn update_preset(&mut self) {
        let Some(id) = self.presets_ui.sel.clone() else { return };
        let Some(name) = self.presets.get(&id).map(|p| p.name.clone()) else { return };
        let b = self.brushes[self.brush].brush.clone();
        match self.presets.update(&id, &b) {
            Ok(_) => {
                self.presets_ui.tex.remove(&id);
                self.status = trf("Пресет обновлён: {0}", &[&name]);
            }
            Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&name, &e]),
        }
    }

    /// Новый пресет из текущих настроек.
    fn create_preset(&mut self, name: &str) {
        let b = self.brushes[self.brush].brush.clone();
        match self.presets.create(name, &b) {
            Ok(id) => {
                self.presets_ui.sel = Some(id);
                // сохранение живёт в «Своих»: после записи остаёмся в этой категории
                self.presets_ui.tab = 2;
                self.status = trf("Пресет сохранён: {0}", &[&name]);
                self.save_settings();
            }
            Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&name, &e]),
        }
    }

    /// Новое имя своему пресету (файл переписывается, карточка не прыгает).
    fn rename_preset(&mut self, id: &str, name: &str) {
        if name.trim().is_empty() {
            return;
        }
        match self.presets.rename(id, name.trim()) {
            Ok(()) => self.status = tr("Пресет переименован").to_string(),
            Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&name, &e]),
        }
    }

    /// Выгрузить выбранный пресет отдельным файлом для пересылки.
    /// Выгрузить все свои пресеты одним архивом: у каждого — настройки текстом
    /// (JSON со всеми параметрами) и образец мазка PNG, плюс общий `presets.json`.
    fn export_preset_dialog(&mut self) {
        self.presets.reload();
        // не в папку пресетов: иначе выгруженный архив всплывёт рядом с ними
        let base = crate::settings::dir().unwrap_or_else(|| self.presets.dir.clone());
        let path = base.join("GrazySAI-presets.zip");
        if !self.native_dialog(files::Ask::SavePreset, &path) {
            self.status = tr("Окно выбора файла недоступно").to_string();
        }
    }

    fn export_presets_to(&mut self, path: std::path::PathBuf) {
        let path = files::with_ext(path, "zip");
        match self.presets.export_all(&path) {
            Ok(n) => self.status = trf("Выгружено пресетов: {0} → {1}", &[&n.to_string(), &path.display().to_string()]),
            Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&path.display(), &e]),
        }
    }

    /// Взять файл пресета или ZIP-архив (из окна выбора или перетащенный) в свою папку.
    fn import_preset_file(&mut self, path: &std::path::Path) {
        match self.presets.import_any(path) {
            Ok(ids) if !ids.is_empty() => {
                let last = ids.last().cloned();
                self.presets_ui.sel = last.clone();
                // импорт — тоже действие категории «Свои»: показываем его там
                self.presets_ui.tab = 2;
                self.save_settings();
                if ids.len() == 1 {
                    let name = last.and_then(|id| self.presets.get(&id)).map(presets::Preset::title).unwrap_or_default();
                    self.status = trf("Пресет импортирован: {0}", &[&name]);
                } else {
                    self.status = trf("Импортировано пресетов: {0}", &[&ids.len().to_string()]);
                }
            }
            Ok(_) => {}
            Err(e) => self.status = trf("Не удалось открыть {0}: {1}", &[&path.display(), &e]),
        }
    }

    /// Палитра GIMP или Krita — в образцы цвета (вместо прежних, по порядку).
    fn load_palette(&mut self, path: &std::path::Path) {
        match paint_formats::palette::load(path) {
            Ok(p) => {
                let n = p.colors.len().min(SWATCHES);
                for (i, slot) in self.swatches.iter_mut().enumerate() {
                    *slot = p.colors.get(i).map(|(c, _)| Color32::from_rgb(c[0], c[1], c[2]));
                }
                self.color_views[4] = true;
                self.status = trf("Палитра «{0}»: {1} цветов в образцах", &[&p.name, &n]);
            }
            Err(e) => self.status = trf("Палитра не открылась: {0}", &[&e]),
        }
    }

    fn set_color(&mut self, c: Color32) {
        let hsv = sai_ui::rgb_to_hsv(c);
        let hue = if hsv[1] == 0.0 { self.hsv[0] } else { hsv[0] };
        self.hsv = [hue, hsv[1], hsv[2]];
    }

    fn color(&self) -> Color32 {
        sai_ui::hsv_to_rgb(self.hsv[0], self.hsv[1], self.hsv[2])
    }

    fn file_name(&self) -> String {
        self.file.as_ref().and_then(|f| f.file_name()).map_or_else(
            || untitled_name(default_doc_ext(&self.doc)),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    fn open(&mut self, path: PathBuf) {
        let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
        if ext == "gpl" || ext == "kpl" {
            self.load_palette(&path);
            return;
        }
        // сторонние кисти и файлы кистей — открытием или перетаскиванием — сразу в библиотеку
        if (path.is_dir() || library::is_brush_file(&path)) && self.lib.is_some() {
            self.import_to_library(&path);
            return;
        }
        if ext == "gbr" || ext == "gih" || ext == "abr" {
            self.add_tip(&path);
            return;
        }
        if ext == "gsplugin" {
            match paint_plugin::load(&path) {
                Ok(p) => self.plugin_install = Some((p, path.clone())),
                Err(e) => self.status = trf("Плагин не открылся: {0}", &[&e]),
            }
            return;
        }
        if ext == "gsbrush" || ext == "gsbrushes" {
            self.open_brush_file(&path);
            return;
        }
        if paint_3d::MODEL_EXTS.contains(&ext.as_str()) {
            self.s3d_new_layer(&path);
            return;
        }
        if ext == "kpp" || ext == "bundle" {
            self.import_krita(&path);
            return;
        }
        if ext == "sut" || ext == "bfps" {
            self.import_csp(&path);
            return;
        }
        if ext == "psd" || ext == "psb" || ext == "ora" || ext == "sssp" || paint_core::io::IMAGE_EXTS.contains(&ext.as_str()) {
            let loaded = read_guarded(|| paint_formats::convert::load(&path));
            match loaded {
                Ok((doc, _notes)) if !self.shows(doc.width, doc.height) => {}
                Ok((doc, notes)) => {
                    self.prepare_tab();
                    self.stop_recording();
                    self.willow_drop_session();
                    self.doc = doc;
                    self.had_vectors = false;
                    self.notes = notes;
                    self.remember_recent(&path);
                    self.file = Some(path);
                    self.show_new = false;
                    // со стартовой страницы — сразу в работу: панель пресетов появляется с холстом
                    if self.startup_new {
                        self.presets_ui.open = true;
                    }
                    self.startup_new = false;
                    self.selected = first_raster(&self.doc.layers).unwrap_or_default();
                    self.live = None;
                    self.ruler.placed = false;
                    self.dirty = false;
                    self.reset_for_new_doc();
                    self.invalidate_all();
                    self.resume_recording();
                }
                Err(e) => self.status = trf("Не удалось открыть {0}: {1}", &[&path.display(), &e]),
            }
            return;
        }
        if ext == "sai" {
            match read_guarded(|| paint_formats::sai1_doc::load(&path).map_err(Into::into)) {
                Ok(loaded) if !self.shows(loaded.document.width, loaded.document.height) => {}
                Ok(loaded) => {
                    self.prepare_tab();
                    self.had_vectors = false;
                    self.stop_recording();
                    self.willow_drop_session();
                    self.doc = loaded.document;
                    self.notes = loaded.warnings;
                    self.remember_recent(&path);
                    self.file = Some(path);
                    self.show_new = false;
                    // со стартовой страницы — сразу в работу: панель пресетов появляется с холстом
                    if self.startup_new {
                        self.presets_ui.open = true;
                    }
                    self.startup_new = false;
                    self.selected = first_raster(&self.doc.layers).unwrap_or_default();
                    self.live = None;
                    self.ruler.placed = false;
                    self.dirty = false;
                    self.reset_for_new_doc();
                    self.invalidate_all();
                    self.resume_recording();
                }
                Err(e) => self.status = trf("Не удалось открыть {0}: {1}", &[&path.display(), &e]),
            }
            return;
        }
        match read_guarded(|| paint_formats::sai2_doc::load(&path).map_err(Into::into)) {
            Ok(loaded) if !self.shows(loaded.document.width, loaded.document.height) => {}
            Ok(loaded) => {
                self.prepare_tab();
                // кривые слоёв контура и фигур теперь сохраняются как были
                self.had_vectors = false;
                self.stop_recording();
                self.willow_drop_session();
                self.doc = loaded.document;
                self.notes = loaded.warnings;
                self.remember_recent(&path);
                self.file = Some(path);
                self.selected = first_raster(&self.doc.layers).unwrap_or_default();
                self.live = None;
                self.ruler.placed = false;
                self.dirty = false;
                self.reset_for_new_doc();
                self.invalidate_all();
                self.resume_recording();
            }
            Err(e) => self.status = trf("Не удалось открыть {0}: {1}", &[&path.display(), &e]),
        }
    }

    /// Забрать поля активного холста во вкладку (на их месте — пустой холст).
    fn take_tab(&mut self) -> Tab {
        // GPU-показ держит экранные плитки вместо CPU-тени: перед сохранением вкладки
        // возвращаем устаревшие ключи в очередь, чтобы кэш вкладки был самодостаточным.
        if self.gpu_live_active || self.gpu_live_end_frame || self.gpu_live_hold {
            self.gpu_live_release_to_cpu();
        }
        self.s3d_finish();
        self.willow_drop_session();
        if let Some(r) = self.rec.as_mut() {
            r.capture(&mut self.doc);
        }
        // Если вкладку забирают посреди прохода со снимком параметров или с отложенной
        // перерисовкой, помечаем видимые экранные плитки неготовыми: при возврате они
        // пересчитаются по актуальному документу, а старые текстуры останутся до готовности.
        if self.render_adjusts.is_some()
            || self.pending_refresh_all
            || self.pending_adjust_refresh
            || self.adjust_version != self.pass_adjust_version
        {
            for t in self.display.values_mut() {
                t.shown.clear();
            }
            self.clear_full_tiles();
            self.queue.clear();
            self.queued.clear();
            self.filled_view = None;
            self.refill_view = true;
            if !self.display.is_empty() {
                self.hold = Some(self.hold.unwrap_or_else(Instant::now));
            }
        }
        let cache = CanvasCache {
            display: std::mem::take(&mut self.display),
            full_tiles: std::mem::take(&mut self.full_tiles),
            level_maps: std::mem::take(&mut self.level_maps),
            disp_level: self.disp_level,
            disp_fallback: std::mem::take(&mut self.disp_fallback),
            disp_evicted: std::mem::take(&mut self.disp_evicted),
            queue: std::mem::take(&mut self.queue),
            queued: std::mem::take(&mut self.queued),
            thumbs: std::mem::take(&mut self.thumbs),
            nav: self.nav.take(),
            nav_dirty: std::mem::take(&mut self.nav_dirty),
            hold: self.hold.take(),
        };
        Tab {
            doc: std::mem::replace(&mut self.doc, Document::new(1, 1)),
            file: self.file.take(),
            ruler: self.ruler,
            notes: std::mem::take(&mut self.notes),
            zoom: self.zoom,
            offset: self.offset,
            selected: std::mem::take(&mut self.selected),
            dirty: self.dirty,
            had_vectors: self.had_vectors,
            view_angle: self.view_angle,
            view_flip: self.view_flip,
            rec: self.rec.take(),
            cache,
            cache_clock: 0,
            fit_pending: self.fit_pending,
        }
    }

    /// Сделать вкладку активной: её поля — в `PaintApp`.
    fn put_tab(&mut self, t: Tab) {
        self.willow_drop_session();
        self.doc = t.doc;
        self.file = t.file;
        self.ruler = t.ruler;
        self.notes = t.notes;
        self.zoom = t.zoom;
        self.offset = t.offset;
        self.selected = t.selected;
        self.dirty = t.dirty;
        self.had_vectors = t.had_vectors;
        self.view_angle = t.view_angle;
        self.view_flip = t.view_flip;
        self.rec = t.rec;
        self.fit_pending = t.fit_pending;
        let c = t.cache;
        self.display = c.display;
        self.full_tiles = c.full_tiles;
        self.level_maps = c.level_maps;
        self.pyramid_plan.clear();
        self.pyramid_slot = 0;
        self.pyramid_pos = 0;
        self.pyramid_initialized = false;
        self.prefetch_pos = 0;
        self.prefetch_more = false;
        self.disp_level = c.disp_level;
        self.disp_fallback = c.disp_fallback;
        self.disp_evicted = c.disp_evicted;
        self.queue = c.queue;
        self.queued = c.queued;
        self.thumbs = c.thumbs;
        self.nav = c.nav;
        self.nav_dirty = c.nav_dirty;
        self.hold = c.hold;
        // Атлас принадлежит текущему документу/вкладке — сбрасываем. GPU-оверлеи
        // (если вкладка возвращается после ленивого снятия) держим до готовности CPU-тени.
        self.gpu_live_reset();
        gpu_live::invalidate_tiles();
        self.live = None;
        self.sel_dirty = true;
        self.pending_refresh_all = false;
        self.pending_layer_refresh.clear();
        self.pending_adjust_refresh = false;
        self.render_adjusts = None;
        self.adjust_version = 0;
        self.pass_adjust_version = 0;
        // Кэш плиток уже актуален (документ не менялся, пока вкладка была неактивна).
        // Очередь только дополняем под текущий вид: окно могло измениться.
        self.view_tiles = None;
        self.filled_view = None;
        self.refill_view = true;
    }

    /// Оставить в памяти кэши недавних вкладок в пределах общего бюджета плиток;
    /// самые старые при переполнении отпускают текстуры и будут пересчитаны при возврате.
    fn trim_tab_caches(&mut self) {
        const TAB_CACHE_TILES: usize = DISPLAY_BUDGET * 2;
        let mut total: usize = self.tabs.iter().flatten().map(|t| t.cache.display.len()).sum();
        if total <= TAB_CACHE_TILES {
            return;
        }
        let mut order: Vec<(u64, usize)> = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.as_ref().map(|t| (t.cache_clock, i)))
            .collect();
        order.sort_unstable();
        for (_, i) in order {
            if total <= TAB_CACHE_TILES {
                break;
            }
            if let Some(t) = self.tabs[i].as_mut() {
                let n = t.cache.display.len();
                if n > 0 {
                    t.cache = CanvasCache::new();
                    total -= n;
                }
            }
        }
    }

    /// Закончить начатое на холсте (штрих, трансформация, окна с предпросмотром) перед сменой вкладки.
    fn settle(&mut self) {
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        self.finish_filter(false);
        self.finish_gradient(true);
        if let Some(d) = self.outline_dialog.take() {
            let keys = self.doc.set_layer_pixels(&d.path, d.original);
            self.invalidate(keys);
        }
        if let Some(d) = self.grow_dialog.take() {
            self.doc.selection = d.original;
        }
        self.sel_poly = None;
        self.finish_text(true);
        self.layer_props = None;
        self.liquify_commit();
        self.willow_commit();
    }

    /// Перейти на вкладку `i`.
    fn switch_tab(&mut self, i: usize) {
        if i == self.active_tab || i >= self.tabs.len() || self.live.is_some() {
            return;
        }
        self.settle();
        self.cache_clock += 1;
        let mut cur = self.take_tab();
        cur.cache_clock = self.cache_clock;
        self.tabs[self.active_tab] = Some(cur);
        let t = self.tabs[i].take().expect("tab slot");
        self.trim_tab_caches();
        self.active_tab = i;
        self.put_tab(t);
    }

    fn cur_view(&self) -> FloatView {
        FloatView { zoom: self.zoom, offset: self.offset, angle: self.view_angle, flip: self.view_flip }
    }

    fn set_view(&mut self, v: FloatView) {
        self.zoom = v.zoom;
        self.offset = v.offset;
        self.view_angle = v.angle;
        self.view_flip = v.flip;
    }

    /// Перейти на вкладку-вид `j` (другой холст — через `switch_tab`).
    fn switch_view(&mut self, j: usize) {
        if j == self.active_view || j >= self.views.len() || self.live.is_some() {
            return;
        }
        self.views[self.active_view].view = self.cur_view();
        let v = self.views[j];
        if v.canvas != self.active_tab {
            self.switch_tab(v.canvas);
            if self.active_tab != v.canvas {
                return;
            }
        }
        self.active_view = j;
        self.set_view(v.view);
    }

    /// «Новый вид» (как в SAI): ещё одна вкладка того же холста рядом с текущей.
    fn new_view(&mut self) {
        let v = TabView { canvas: self.active_tab, view: self.cur_view() };
        self.views[self.active_view] = v;
        self.views.insert(self.active_view + 1, v);
        self.active_view += 1;
    }

    /// Закрыть вкладку-вид: если у холста есть другие виды — только её, иначе сам холст.
    fn request_close_view(&mut self, j: usize) {
        let Some(v) = self.views.get(j).copied() else { return };
        if self.live.is_some() {
            return;
        }
        let Some(other) = (0..self.views.len()).find(|&k| k != j && self.views[k].canvas == v.canvas) else {
            self.request_close_tab(v.canvas);
            return;
        };
        if j == self.active_view {
            self.switch_view(other);
        }
        self.views.remove(j);
        if self.active_view > j {
            self.active_view -= 1;
        }
    }

    /// Убрать виды закрытого холста `i` и сдвинуть номера холстов после него.
    fn drop_views_of(&mut self, i: usize) {
        let before = self.views[..self.active_view].iter().filter(|v| v.canvas == i).count();
        let active_gone = self.views[self.active_view].canvas == i;
        self.views.retain(|v| v.canvas != i);
        for v in &mut self.views {
            if v.canvas > i {
                v.canvas -= 1;
            }
        }
        if active_gone {
            self.active_view = self.views.iter().position(|v| v.canvas == self.active_tab).unwrap_or(0);
            self.set_view(self.views[self.active_view].view);
        } else {
            self.active_view -= before;
        }
    }

    /// Перед новым холстом или открытием: если текущий холст уже в деле — новая вкладка
    /// (как в SAI каждый холст — своя вкладка), иначе — на месте пустого.
    fn prepare_tab(&mut self) {
        let pristine = self.file.is_none() && !self.dirty && !self.doc.can_undo();
        if pristine {
            return;
        }
        self.settle();
        self.views[self.active_view].view = self.cur_view();
        self.cache_clock += 1;
        let mut cur = self.take_tab();
        cur.cache_clock = self.cache_clock;
        self.tabs[self.active_tab] = Some(cur);
        self.tabs.push(None);
        self.active_tab = self.tabs.len() - 1;
        self.trim_tab_caches();
        self.views.push(TabView { canvas: self.active_tab, view: self.cur_view() });
        self.active_view = self.views.len() - 1;
        self.dirty = false;
        self.had_vectors = false;
        self.view_angle = 0.0;
        self.view_flip = false;
        self.ruler = ruler::Ruler::default();
    }

    /// Закрыть вкладку `i` (без вопросов); последняя закрытая — стартовая страница.
    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        if i != self.active_tab {
            self.tabs.remove(i);
            if self.active_tab > i {
                self.active_tab -= 1;
            }
            self.drop_views_of(i);
            return;
        }
        self.settle();
        if self.tabs.len() == 1 {
            self.enter_startup_page();
            return;
        }
        self.stop_recording();
        self.tabs.remove(i);
        let next = i.min(self.tabs.len() - 1);
        let t = self.tabs[next].take().expect("tab slot");
        self.active_tab = next;
        self.put_tab(t);
        self.drop_views_of(i);
    }

    /// Вернуться на стартовую страницу: сверху выбор нового холста, снизу «Открыть».
    /// Вызывается, когда закрыт последний холст, и по красной кнопке окна на macOS.
    fn enter_startup_page(&mut self) {
        self.closing_all = false;
        self.close_ask = None;
        self.close_key = None;
        self.close_save = None;
        self.exit_ask = false;
        self.exit_saving = false;
        self.exit_waiting = None;
        self.new_canvas_in_place(1, 1);
        self.tabs = vec![None];
        self.views = vec![TabView { canvas: 0, view: FloatView { zoom: 1.0, offset: Vec2::ZERO, angle: 0.0, flip: false } }];
        self.active_tab = 0;
        self.active_view = 0;
        self.dirty = false;
        self.startup_new = true;
        self.show_new = false;
        self.show_open = false;
        self.picker_open = false;
        self.file_dialog = None;
        self.show_save_as = false;
        self.recovery = recovery_entries();
        // Стартовая страница открывается заново: миниатюры могли устареть
        // (автосохранение перезаписало копию под тем же именем).
        self.recovery_strip = Default::default();
        self.home_calendar.reset_for_home();
        self.recent_works.clear_selection();
        self.preset_sel = Some(0);
        if let Some((_, w, h)) = self.canvas_presets.first().cloned() {
            self.new_size = [w, h];
        }
        self.new_rot = 1.0;
        self.new_rot_start = 0.0;
        self.new_rot_target = 0.0;
        self.new_rotated = false;
        self.new_rot_from = self.new_size;
        self.new_opts_open = false;
        self.new_size_open = false;
    }

    /// Закрыть вкладку, спросив, если в ней есть несохранённое.
    fn request_close_tab(&mut self, i: usize) {
        let dirty = if i == self.active_tab { self.dirty } else { self.tabs.get(i).and_then(|t| t.as_ref()).is_some_and(|t| t.dirty) };
        if dirty {
            self.close_ask = Some(i);
        } else {
            self.close_tab(i);
        }
    }

    /// «Да (Y)» в большой панели закрытия: перейти на этот холст, сохранить его и
    /// закрыть вкладку, как только файл действительно записан.
    fn close_and_save(&mut self, i: usize) {
        if i >= self.tabs.len() || (i != self.active_tab && self.tabs[i].is_none()) {
            return;
        }
        if i != self.active_tab {
            if let Some(v) = self.views.iter().position(|v| v.canvas == i) {
                self.switch_view(v);
            }
        }
        if self.active_tab != i {
            return;
        }
        if !self.dirty {
            self.close_tab(i);
            self.close_all_step();
            return;
        }
        self.close_save = Some(i);
        self.save();
    }

    /// Отложенное закрытие после «Да (Y)»: ждём окно сохранения и закрываем вкладку,
    /// только если сохранение прошло (отмена окна пути оставляет холст открытым).
    fn poll_close_save(&mut self) {
        let Some(i) = self.close_save else { return };
        if self.close_ask.is_some() || self.show_save_as || self.file_dialog.is_some() || self.viewer.is_some() {
            return;
        }
        self.close_save = None;
        if self.active_tab == i && !self.dirty {
            self.close_tab(i);
            self.close_all_step();
        }
    }

    /// Запомнить файл в «Недавних» (как «Recent» в SAI): сверху, без повторов, до 10.
    fn remember_recent(&mut self, path: &std::path::Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(10);
    }

    /// В окне — холсты до 30000×30000 (ядро и конвертер умеют до 100000×100000, как `.sai2`).
    /// Больше — сообщение, `false`.
    fn shows(&mut self, w: u32, h: u32) -> bool {
        if w <= MAX_SIDE && h <= MAX_SIDE {
            return true;
        }
        self.status = trf("Холст {0}×{1} слишком велик для окна программы (больше 30000 точек по стороне); перевести его в другой формат можно программой GrazySAI-Convert", &[&w, &h]);
        false
    }

    fn new_canvas(&mut self, w: u32, h: u32) {
        if !self.shows(w, h) {
            return;
        }
        self.prepare_tab();
        self.new_canvas_in_place(w, h);
    }

    fn new_canvas_in_place(&mut self, w: u32, h: u32) {
        self.willow_drop_session();
        self.stop_recording();
        self.doc = new_document(w, h);
        self.had_vectors = false;
        self.file = None;
        self.notes.clear();
        self.selected = vec![0];
        self.live = None;
        self.ruler.placed = false;
        self.reset_for_new_doc();
        self.invalidate_all();
    }

/// Сохранить в `.sai2`: в тот же файл или, если его нет или в нём были кривые, — спросить путь.
    fn save(&mut self) {
        if self.filter.is_some() {
            self.finish_filter(true);
        }
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        match self.save_target() {
            Some(f) => self.save_to(f),
            None => self.ask_save_as(),
        }
    }

    /// «Сохранить с номером»: следующий свободный номер рядом с текущим файлом.
    fn save_numbered(&mut self) {
        if self.filter.is_some() {
            self.finish_filter(true);
        }
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        match self.save_target() {
            Some(f) => self.save_to(numbered_path(&f)),
            _ => self.ask_save_as(),
        }
    }

    /// Файл, в который можно сохранять без вопросов: формат держит слои и не теряет того,
    /// что хранится только в `.sai2` (контуры) или только в `.sssp` (три коррекции C3).
    fn save_target(&self) -> Option<PathBuf> {
        let f = self.file.clone()?;
        if self.had_vectors {
            return None;
        }
        let ext = layered_ext(&f)?;
        if has_sssp_only(&self.doc.layers) && ext != "sssp" {
            return None;
        }
        Some(f)
    }

    fn ask_save_as(&mut self) {
        let fallback = default_doc_ext(&self.doc);
        let base = self.file.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join(untitled_name(fallback)));
        let suggested = if self.had_vectors {
            let stem = base.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            base.with_file_name(format!("{stem}-paint-rs.sai2"))
        } else if let Some(current) = layered_ext(&base) {
            // Не даём молча потерять содержимое при сохранении поверх старого файла:
            // водяной край требует .sai2, три коррекции C3 — .sssp. TIFF держит слои, как PSD.
            let target = if fallback == "sai2" && current != "sai2" {
                "sai2"
            } else if fallback == "sssp" && current != "sssp" {
                "sssp"
            } else if current == "sai2" && fallback != "sai2" {
                fallback
            } else {
                current
            };
            base.with_extension(target)
        } else {
            base.with_extension(fallback)
        };
        self.save_path = suggested.display().to_string();
        if self.always_viewer {
            self.open_viewer(file_viewer::Mode::Save);
            return;
        }
        if !self.native_dialog(files::Ask::SaveAs, &suggested) {
            self.show_save_as = true;
        }
    }

    /// «Открыть…»: системное окно, без него — встроенное.
    /// Открыть свой обозреватель файлов.
    fn open_viewer(&mut self, mode: file_viewer::Mode) {
        let dir = self
            .file
            .as_ref()
            .and_then(|f| f.parent().map(|p| p.to_path_buf()))
            .or_else(|| self.viewer_dir.clone())
            .unwrap_or_else(file_viewer::home);
        let name = if mode == file_viewer::Mode::Save {
            self.file
                .as_ref()
                .and_then(|f| f.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| untitled_name(default_doc_ext(&self.doc)))
        } else {
            String::new()
        };
        let mut v = file_viewer::FileViewer::new(mode, dir, name, self.viewer_marks.clone());
        (v.view, v.sort) = self.viewer_view;
        self.viewer = Some(v);
    }

    /// Окно обозревателя и его ответ.
    fn viewer_window(&mut self, ctx: &egui::Context) {
        let Some(v) = self.viewer.as_mut() else { return };
        let out = v.show(ctx).or_else(|| v.overwrite_window(ctx));
        let Some(out) = out else { return };
        let v = self.viewer.take().unwrap();
        self.viewer_marks = v.bookmarks.clone();
        self.viewer_dir = Some(v.dir.clone());
        self.viewer_view = (v.view, v.sort);
        self.save_settings();
        match out {
            file_viewer::Outcome::Open(p) => {
                self.open_path = p.display().to_string();
                self.open(p);
            }
            file_viewer::Outcome::Save(p) => self.save_to(p),
            file_viewer::Outcome::Cancel => {}
        }
    }

    /// «Файл → Открыть…» (и Ctrl+O): окно с недавними миниатюрами по 4 в ряд.
    /// Слева в нём тоже есть «新建画布» и «打开…» (последняя ведёт к системному диалогу).
    fn ask_open(&mut self) {
        self.picker_open = true;
        self.home_calendar.reset_for_picker();
    }

    /// Системный диалог выбора файла (или встроенное окно пути, если он недоступен).
    fn ask_open_native(&mut self) {
        if self.always_viewer {
            self.open_viewer(file_viewer::Mode::Open);
            return;
        }
        let base = self
            .file
            .clone()
            .or_else(|| (!self.open_path.trim().is_empty()).then(|| PathBuf::from(self.open_path.trim())))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("x"));
        if !self.native_dialog(files::Ask::Open, &base) {
            self.show_open = true;
        }
    }

    /// Открыть системное окно, если можно; `false` — нужно встроенное.
    fn native_dialog(&mut self, ask: files::Ask, suggested: &std::path::Path) -> bool {
        if !files::native() {
            return false;
        }
        if self.file_dialog.is_some() {
            return true; // одно окно за раз
        }
        let Some(ctx) = self.ctx.clone() else { return false };
        self.file_dialog = Some(files::ask(ask, suggested, &ctx));
        true
    }

    /// Ответ системного окна, если пришёл.
    fn poll_file_dialog(&mut self) {
        let Some(answer) = self.file_dialog.as_ref().and_then(|d| d.poll()) else { return };
        let ask = self.file_dialog.take().map(|d| d.ask).unwrap_or(files::Ask::Open);
        match (answer, ask) {
            (files::Answer::Path(p), files::Ask::Open) => {
                self.open_path = p.display().to_string();
                self.open(p);
            }
            (files::Answer::Path(p), files::Ask::SaveAs) => {
                let ext = layered_ext(&p).unwrap_or_else(|| default_doc_ext(&self.doc));
                self.save_to(files::with_ext(p, ext));
            }
            (files::Answer::Path(p), files::Ask::Export(ext)) => self.export_to(files::with_ext(p, ext), ext),
            (files::Answer::Path(p), files::Ask::AnimExport(k)) => {
                let ext = if k == 3 { "mp4" } else if k == 0 { "gif" } else { "png" };
                self.run_anim_export(k, files::with_ext(p, ext));
            }
            (files::Answer::Unavailable, files::Ask::AnimExport(k)) => {
                let p = self.anim_export_default(k);
                self.run_anim_export(k, p);
            }
            (files::Answer::Path(p), files::Ask::RecordExport(zip)) => self.run_record_export(files::with_ext(p, if zip { "zip" } else { "png" })),
            (files::Answer::Unavailable, files::Ask::RecordExport(zip)) => {
                let p = self.record_export_default(zip);
                self.run_record_export(p);
            }
            (files::Answer::Path(p), files::Ask::Model3d(add)) => {
                if add {
                    self.s3d_add_model(&p);
                } else {
                    self.s3d_new_layer(&p);
                }
            }
            (files::Answer::Unavailable, files::Ask::Model3d(_)) => self.status = String::from(tr("Окно выбора файла недоступно; перетащите файл модели в окно")),
            (files::Answer::Path(p), files::Ask::Reference) => self.add_reference(&p),
            (files::Answer::Path(p), files::Ask::Tip) => self.add_tip(&p),
            (files::Answer::Path(p), files::Ask::Blot) => self.add_blot(&p),
            (files::Answer::Path(p), files::Ask::LibraryAdd) => self.import_batch(vec![p]),
            (files::Answer::Many(v), files::Ask::LibraryAdd) => self.import_batch(v),
            (files::Answer::Many(_), _) => {}
            (files::Answer::Unavailable, files::Ask::LibraryAdd) => self.status = String::from(tr("Перетащите файлы кистей в окно — они попадут в библиотеку")),
            (files::Answer::Path(p), files::Ask::Watermark) => {
                self.watermark.image = Some(p);
                self.watermark_preview = None;
            }
            (files::Answer::Path(p), files::Ask::SaveBrush(i)) => self.save_brush_file(files::with_ext(p, "gsbrush"), Some(i)),
            (files::Answer::Path(p), files::Ask::SaveBrushSet) => self.save_brush_file(files::with_ext(p, "gsbrushes"), None),
            (files::Answer::Path(p), files::Ask::SavePreset) => self.export_presets_to(p),
            (files::Answer::Path(p), files::Ask::ImportPreset) => self.import_preset_file(&p),
            (files::Answer::Unavailable, files::Ask::SavePreset) | (files::Answer::Unavailable, files::Ask::ImportPreset) => {
                self.status = String::from(tr("Окно выбора файла недоступно"))
            }
            (files::Answer::Path(p), files::Ask::SaveCanvasPreset(id)) => self.export_canvas_preset_to(&id, p),
            (files::Answer::Path(p), files::Ask::SaveCanvasPresets) => self.export_canvas_presets_to(p),
            (files::Answer::Path(p), files::Ask::ImportCanvasPreset) => self.import_canvas_preset_file(&p),
            (files::Answer::Unavailable, files::Ask::SaveCanvasPreset(_))
            | (files::Answer::Unavailable, files::Ask::SaveCanvasPresets)
            | (files::Answer::Unavailable, files::Ask::ImportCanvasPreset) => {
                self.status = String::from(tr("Окно выбора файла недоступно"))
            }
            (files::Answer::Unavailable, files::Ask::Open) => self.show_open = true,
            (files::Answer::Unavailable, files::Ask::SaveAs) => self.show_save_as = true,
            (files::Answer::Unavailable, files::Ask::Export(ext)) => {
                let path = self.export_default(ext);
                self.export_to(path, ext);
            }
            (files::Answer::Unavailable, files::Ask::Reference) => self.status = String::from(tr("Перетащите картинку в окно с Ctrl")),
            (files::Answer::Unavailable, files::Ask::SaveBrush(i)) => {
                let p = self.brush_default_path(Some(i));
                self.save_brush_file(p, Some(i));
            }
            (files::Answer::Unavailable, files::Ask::SaveBrushSet) => {
                let p = self.brush_default_path(None);
                self.save_brush_file(p, None);
            }
            (files::Answer::Unavailable, files::Ask::Tip) => self.status = String::from(tr("Перетащите картинку в окно с Shift — она станет отпечатком кисти")),
            (files::Answer::Unavailable, files::Ask::Blot) => self.status = String::from(tr("无法打开图片选择窗口")),
            (files::Answer::Cancelled, _) | (_, files::Ask::SavePlugin) | (_, files::Ask::OpenWasm) | (_, files::Ask::Watermark) => {}
        }
    }

    fn save_to(&mut self, path: PathBuf) {
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        let old_key = recovery_key(self.file.as_deref(), &self.doc, &self.recovery_session);
        let started = Instant::now();
        let result: Result<Vec<String>, Box<dyn std::error::Error>> =
            paint_formats::convert::save(&self.doc, &path, paint_formats::psd::SaveOptions { big: false, deep: self.opts.psd16, exact: self.opts.psd_exact });
        match result {
            Ok(notes) => {
                let mut msg = trf("Сохранено: {0} (за {1} с)", &[&path.display(), &format!("{:.1}", started.elapsed().as_secs_f32())]);
                if !notes.is_empty() {
                    msg += &trf("; упрощено: {0}", &[&notes.join("; ")]);
                }
                self.status = msg;
                self.remember_recent(&path);
                self.recording_saved_as(&path);
                self.file = Some(path.clone());
                self.dirty = false;
                self.had_vectors = false;
                self.drop_recovery_key(&old_key);
                self.drop_recovery_key(&recovery_key(Some(&path), &self.doc, &self.recovery_session));
            }
            Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&path.display(), &e]),
        }
    }

    /// Экспорт: спросить, куда (`jpg` и `png` — сведённая картинка, `psd` — слои).
    fn export_as(&mut self, ext: &'static str) {
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        if self.filter.is_some() {
            self.finish_filter(true);
        }
        let path = self.export_default(ext);
        if !self.native_dialog(files::Ask::Export(ext), &path) {
            self.export_to(path, ext);
        }
    }

    /// Куда экспорт по умолчанию: рядом с файлом или в рабочую папку.
    fn export_default(&self, ext: &str) -> PathBuf {
        match &self.file {
            Some(f) => f.with_extension(format!("export.{ext}")),
            None => std::env::current_dir().unwrap_or_default().join(format!("grazysai-export.{ext}")),
        }
    }

    fn export_to(&mut self, path: PathBuf, ext: &str) {
        let result: Result<Vec<String>, Box<dyn std::error::Error>> = match ext {
            "psd" | "psb" | "ora" | "sssp" => paint_formats::convert::save(&self.doc, &path, paint_formats::psd::SaveOptions { big: false, deep: self.opts.psd16, exact: self.opts.psd_exact }),
            _ if !self.doc.fits_flat() => Err(trf("Холст {0}×{1} слишком велик для этого действия: нужно больше 2 ГБ памяти разом", &[&self.doc.width, &self.doc.height]).into()),
            _ => {
                let mut img = self.doc.flatten();
                if self.watermark_on {
                    paint_formats::watermark::apply(&mut img, self.doc.width, self.doc.height, &self.watermark);
                }
                paint_core::io::save_image(&path, self.doc.width, self.doc.height, &img).map(|_| Vec::new())
            }
        };
        self.status = match result {
            Ok(notes) if notes.is_empty() => trf("Сохранено: {0}", &[&path.display()]),
            Ok(notes) => trf("Сохранено: {0}; упрощено: {1}", &[&path.display(), &notes.join("; ")]),
            Err(e) => trf("Не удалось сохранить {0}: {1}", &[&path.display(), &e]),
        };
    }

    /// Подготовить вид под только что загруженный документ до первой очереди плиток:
    /// сбросить LOD/видимую область прошлого документа, чтобы `invalidate_all` не поставил
    /// в очередь плитки по старым `view_tiles`/`disp_level`. Вид «по окну» и очередь
    /// посчитаются в первом же кадре `canvas()` уже по новому документу.
    fn reset_for_new_doc(&mut self) {
        self.fit_pending = true;
        self.open_burst = true;
        // Прогрев mip-пирамиды холстовой текстуры здесь, на потоке интерфейса: если
        // строить её лениво из первого параллельного залпа показа, потоки пула
        // простаивают на мьютексе кэша и первый кадр открытия растягивается втрое.
        if self.doc.canvas_paper_active() {
            let _ = self.doc.canvas_paper_fx();
        }
        self.disp_level = 0;
        self.view_tiles = None;
        self.filled_view = None;
        self.queue.clear();
        self.queued.clear();
        self.clear_full_tiles();
        self.render_adjusts = None;
        self.pending_adjust_refresh = false;
        self.adjust_version = 0;
        self.pass_adjust_version = 0;
    }

    /// Сбросить пирамиду экранных плиток LOD (строится заново фоном).
    fn reset_pyramid(&mut self) {
        self.level_maps.clear();
        self.pyramid_plan.clear();
        self.pyramid_slot = 0;
        self.pyramid_pos = 0;
        self.pyramid_initialized = false;
        self.disp_fallback = None;
    }

    pub(crate) fn clear_full_tiles(&mut self) {
        self.full_tiles.clear();
        self.prefetch_pos = 0;
        self.reset_pyramid();
    }

    fn invalidate_all(&mut self) {
        if std::env::var_os("PAINT_TIMING").is_some() {
            self.timing = Some(Instant::now());
        }
        self.sel_dirty = true;
        self.transform = None;
        if let Some(f) = self.filter.take() {
            self.filter_last = Some(FilterDialog { original: Default::default(), sel: Default::default(), ..f });
        }
        self.move_drag = None;
        self.thumbs.clear();
        self.pending_refresh_all = false;
        self.pending_layer_refresh.clear();
        self.pending_adjust_refresh = false;
        self.render_adjusts = None;
        self.pass_adjust_version = self.adjust_version;
        self.gpu_live_reset();
        gpu_live::invalidate_tiles();
        self.display.clear();
        self.clear_full_tiles();
        self.disp_evicted.clear();
        self.queue.clear();
        self.queued.clear();
        // Считать весь холст сразу незачем: на 8K это десятки тысяч плиток и гигабайты
        // загрузок на видеокарту, а видно из них сотни. Видимые — сразу, остальные — когда
        // попадут в окно (fill_view_queue).
        self.refill_view = true;
        self.fill_view_queue();
    }

    /// Пересчитать весь холст после смены свойств слоя (непрозрачность, режим, видимость…):
    /// прежняя картинка остаётся на экране, пока плитки не пересчитаны, — без мигания.
    fn refresh_all(&mut self) {
        self.clear_full_tiles();
        self.refresh_all_keep();
    }

    /// Пересчитать весь холст, но не трогать кэш полноразмерных плиток (смена LOD).
    fn refresh_all_keep(&mut self) {
        if self.gpu_live_active || self.gpu_live_end_frame || self.gpu_live_hold {
            self.gpu_live_release_to_cpu();
        }
        self.render_adjusts = None;
        // Старые точки на экране остаются до пересчёта (без мигания), но помечены как
        // неготовые: видимые плитки уйдут в очередь, дальние — когда станут видны.
        for t in self.display.values_mut() {
            t.shown.clear();
        }
        if !self.display.is_empty() {
            self.hold = Some(self.hold.unwrap_or_else(Instant::now));
        }
        self.refill_view = true;
        self.fill_view_queue();
    }

    /// Быстрое обновление экрана при смене параметров холстовой текстуры «小p» (масштаб,
/// поворот, цвет, кривые): базовые плитки слоёв (`full_tiles`) не пересчитываются —
/// из них параллельно заново собираются только экранные плитки текущего масштаба.
    fn refresh_canvas_paper_display(&mut self) {
        if self.gpu_live_active || self.gpu_live_end_frame || self.gpu_live_hold {
            self.gpu_live_release_to_cpu();
        }
        self.hold = None;
        let level = self.disp_level;
        // Все базовые плитки, из которых сейчас собраны экранные.
        let mut needed: HashSet<Key> = HashSet::new();
        for t in self.display.values() {
            needed.extend(t.shown.iter().copied());
        }
        let mut bases: HashMap<Key, std::sync::Arc<Vec<u8>>> = HashMap::with_capacity(needed.len());
        for k in &needed {
            if let Some(px) = self.full_tiles.get(*k) {
                bases.insert(*k, px);
            }
        }
        let doc = &self.doc;
        let mut jobs: Vec<((i32, i32), Vec<(Key, std::sync::Arc<Vec<u8>>)>)> = Vec::with_capacity(self.display.len());
        let mut drop_dks: Vec<(i32, i32)> = Vec::new();
        for (&dk, t) in self.display.iter() {
            let mut items = Vec::with_capacity(t.shown.len());
            let mut ok = !t.shown.is_empty();
            for &k in &t.shown {
                match bases.get(&k) {
                    Some(px) => items.push((k, px.clone())),
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                jobs.push((dk, items));
            } else {
                drop_dks.push(dk);
            }
        }
        let span = DT << level;
        let cs = if level == 0 { TILE as usize } else { (TILE >> level) as usize };
        let build = |dk: (i32, i32), items: &[(Key, std::sync::Arc<Vec<u8>>)]| -> Vec<Color32> {
            let mut pixels = vec![Color32::TRANSPARENT; (DT * DT) as usize];
            for (k, base) in items {
                let k = *k;
                let kdk = ((k.0 * TILE).div_euclid(span), (k.1 * TILE).div_euclid(span));
                if kdk != dk {
                    continue;
                }
                let (ox, oy) = ((k.0 * TILE - kdk.0 * span) >> level, (k.1 * TILE - kdk.1 * span) >> level);
                let full = doc.canvas_paper_display_bytes(k, base.as_slice());
                let block = decode_tile_level(&full, level);
                for y in 0..cs {
                    let dst = ((oy + y as i32) * DT + ox) as usize;
                    pixels[dst..dst + cs].copy_from_slice(&block[y * cs..y * cs + cs]);
                }
            }
            pixels
        };
        let results: Vec<((i32, i32), Vec<Color32>)> = if jobs.len() < 2 {
            jobs.iter().map(|(dk, items)| (*dk, build(*dk, items))).collect()
        } else {
            paint_core::par::collect(jobs.len(), |i| {
                let (dk, items) = &jobs[i];
                (*dk, build(*dk, items))
            })
        };
        for (dk, pixels) in results {
            if let Some(t) = self.display.get_mut(&dk) {
                t.pixels = pixels;
                t.dirty = (1u64 << (SUB * SUB)) - 1;
                t.gpu = None;
            }
        }
        let any_dropped = !drop_dks.is_empty();
        for dk in drop_dks {
            self.display.remove(&dk);
        }
        // Сброшенные экранные плитки (например, ещё не сведённые после добавления
        // коррекции/текстуры) нужно вернуть в очередь: иначе при том же виде
        // `fill_view_queue` считает вид уже набранным и плитка навсегда остаётся прозрачной.
        if any_dropped || self.display.is_empty() || !needed.iter().all(|k| bases.contains_key(k)) {
            self.refill_view = true;
            self.fill_view_queue();
        }
        // Пирамида других уровней и fallback устарели — пересоберутся из базовых плиток фоном.
        self.reset_pyramid();
        self.dirty = true;
    }

    /// Смена «小p» включена/выключена (или режим холстовой текстуры изменился): базовый кэш
    /// меняет смысл (альфа против шашки), поэтому его нужно собрать заново.
    fn canvas_paper_structure_changed(&mut self) {
        if self.gpu_live_active || self.gpu_live_end_frame || self.gpu_live_hold {
            self.gpu_live_release_to_cpu();
        }
        self.clear_full_tiles();
        self.refresh_all_keep();
        self.dirty = true;
    }

    /// Выполнить отложенные правки интерфейса одним заходом перед рендером кадра.
    fn apply_pending_refresh(&mut self) {
        if self.adjust_version != self.pass_adjust_version {
            self.pending_refresh_all = true;
            self.pending_adjust_refresh = true;
        }
        if self.pending_refresh_all {
            // Пока идёт проход по видимым плиткам, новый не начинаем: иначе плитки
            // считались бы с разными параметрами (та самая волна сверху вниз). Текущий
            // проход дорисует кадр целиком, затем начнётся следующий — со свежим снимком.
            if self.visible_pending() {
                return;
            }
            self.pending_refresh_all = false;
            self.pending_layer_refresh.clear();
            let snapshot = if self.pending_adjust_refresh {
                self.pending_adjust_refresh = false;
                Some(std::sync::Arc::new(self.doc.adjust_snapshot()))
            } else {
                None
            };
            if snapshot.is_some() {
                self.pass_adjust_version = self.adjust_version;
            }
            self.clear_full_tiles();
            self.refresh_all();
            self.render_adjusts = snapshot;
            return;
        }
        if self.pending_layer_refresh.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.pending_layer_refresh);
        let mut seen: HashSet<Vec<usize>> = HashSet::new();
        for p in paths {
            if seen.insert(p.clone()) {
                self.refresh_layer(&p);
            }
        }
    }

    /// Доставить в очередь видимые плитки холста, которых ещё нет в экранных плитках.
    /// Так панорама и смена уровня считают только то, что действительно видно.
    fn fill_view_queue(&mut self) {
        let (tw, th) = ((self.doc.width as i32 + TILE - 1) / TILE, (self.doc.height as i32 + TILE - 1) / TILE);
        // бесшовный режим показывает холст и восемь копий — вид «бесконечный», нужны все плитки
        let bounds = if self.wrap_around {
            [0, 0, tw - 1, th - 1]
        } else {
            let Some([x0, y0, x1, y1]) = self.view_tiles else { return };
            // запас в одну экранную плитку: панорама не показывает пустой край, пока
            // подъезжающие плитки ещё считаются
            let m = SUB << self.disp_level;
            [(x0 - m).max(0), (y0 - m).max(0), (x1 + m).min(tw - 1), (y1 + m).min(th - 1)]
        };
        let [xa, ya, xb, yb] = bounds;
        if xa > xb || ya > yb {
            return;
        }
        if !self.refill_view && self.filled_view == Some((bounds, self.disp_level)) {
            return;
        }
        let mut need = Vec::new();
        for ty in ya..=yb {
            for tx in xa..=xb {
                let key = (tx, ty);
                let dk = self.disp_key(key);
                let have = self.display.get(&dk).is_some_and(|t| t.shown.contains(&key));
                if !have && !self.queued.contains(&key) {
                    need.push(key);
                }
            }
        }
        for k in need {
            if self.queued.insert(k) {
                self.queue.push_back(k);
            }
        }
        self.filled_view = Some((bounds, self.disp_level));
        self.refill_view = false;
    }

    /// Пересчитать плитки одного слоя (видимость, свойства): прежняя картинка — до готовности.
    fn refresh_layer(&mut self, path: &[usize]) {
        match self.doc.layer(path).and_then(paint_core::document::layer_tiles) {
            Some(keys) => self.invalidate(keys),
            None => {
                self.clear_full_tiles();
                self.refresh_all();
            }
        }
    }

    /// Выбор строки слоя: обычный щелчок — один слой, Shift — диапазон от прошлого якоря,
    /// Ctrl/⌘ — переключение одной строки (снять или добавить). Текущий слой (`selected`)
    /// всегда остаётся одним из выбранных: в него рисуем.
    fn select_layer_row(&mut self, path: &[usize], mods: egui::Modifiers) {
        let path = path.to_vec();
        if mods.shift {
            let order = if self.layer_order_last.is_empty() {
                vec![path.clone()]
            } else {
                self.layer_order_last.clone()
            };
            let anchor = self
                .layer_anchor
                .as_ref()
                .filter(|a| order.iter().any(|p| p == *a))
                .cloned()
                .unwrap_or_else(|| self.selected.clone());
            let (Some(a), Some(b)) = (
                order.iter().position(|p| *p == anchor),
                order.iter().position(|p| *p == path),
            ) else {
                self.selected = path.clone();
                self.layer_sel = vec![path.clone()];
                self.layer_anchor = Some(path);
                return;
            };
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            self.layer_sel = order[lo..=hi].to_vec();
            self.selected = path;
            // якорь не двигаем: следующий Shift тянет диапазон от того же слоя, как в SAI
            return;
        }
        if mods.command {
            if self.layer_sel.len() > 1 && self.layer_sel.iter().any(|p| *p == path) {
                self.layer_sel.retain(|p| *p != path);
                if self.selected == path {
                    if let Some(last) = self.layer_sel.last() {
                        self.selected = last.clone();
                    }
                }
            } else if !self.layer_sel.iter().any(|p| *p == path) {
                self.layer_sel.push(path.clone());
                self.selected = path.clone();
            }
            self.layer_anchor = Some(path);
            return;
        }
        self.selected = path.clone();
        self.layer_sel = vec![path.clone()];
        self.layer_anchor = Some(path);
    }

    /// В очереди есть плитки, видимые в окне.
    pub(crate) fn visible_pending(&self) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        match self.view_tiles {
            Some([x0, y0, x1, y1]) => (y0..=y1).any(|y| (x0..=x1).any(|x| self.queued.contains(&(x, y)))),
            None => !self.queue.is_empty(),
        }
    }

    fn tile_visible(&self, k: Key) -> bool {
        self.view_tiles.is_none_or(|[x0, y0, x1, y1]| (x0..=x1).contains(&k.0) && (y0..=y1).contains(&k.1))
    }

    /// Держать прежнюю картинку, пока в очереди есть видимые плитки (не дольше 2 с: долгий
    /// пересчёт лучше показывать по ходу, чем стоять).
    fn update_hold(&mut self) {
        let Some(t) = self.hold else { return };
        // тащат мышью (ползунок, перенос) — правки идут без перерыва, держать нельзя.
        // Но штрих кистью — тоже «перетаскивание»: во время него держим кадр, иначе на
        // переднем крае большой кисти мелькает ещё не сведённая (пустая) плитка.
        let dragging = self.ctx.as_ref().is_some_and(|c| c.input(|i| i.pointer.is_decidedly_dragging()));
        let painting = self.live.is_some();
        // Перетаскивание ползунка в панели — не повод бросать кадр: наоборот, держим прежнюю
        // картинку, пока все видимые плитки не будут готовы, иначе экран обновляется волной
        // сверху вниз. А вот панорама/перенос по самому холсту должны идти за курсором.
        let dragging_canvas = dragging && self.ctx.as_ref().is_some_and(|c| c.input(|i| i.pointer.interact_pos().is_some_and(|p| self.view.contains(p))));
        // Кисть держит кадр только на время сведения видимых плиток: если не успеваем,
        // лучше показать недосведённое, чем отставать от пера (раньше ждали до 2 с).
        let cap = if painting { Duration::from_millis(80) } else { Duration::from_secs(2) };
        if !self.visible_pending() || (dragging_canvas && !painting) || t.elapsed() > cap {
            self.hold = None;
            // показать новое в следующем кадре, даже если очередь уже пуста
            if let Some(c) = &self.ctx {
                c.request_repaint();
            }
        }
    }

    /// Отметить плитку холста как неготовую в экранной плите (покажется по приходу вида).
    fn clear_shown(&mut self, key: Key) {
        let dk = self.disp_key(key);
        if let Some(t) = self.display.get_mut(&dk) {
            t.shown.remove(&key);
        }
    }

    /// Плитки, чей результат пространственных коррекций/эффектов зависит от новых точек
    /// штриха: берём фактические границы покрытия в каждой затронутой плитке и расширяем
    /// на пиксельный `reach`, а не помечаем весь квадрат соседних плиток. Штрих в середине
    /// плитки не трогает соседей; у края добавляются только реально задетые плитки (включая
    /// несколько колец при большом запасе «Хроматической аберрации»).
    fn live_spatial_keys(&self, keys: &[Key], reach: i32) -> Vec<Key> {
        if reach <= 0 {
            return keys.to_vec();
        }
        let t = TILE as i32;
        let Some(live) = self.live.as_ref() else { return keys.to_vec() };
        let tw = ((self.doc.width as i32 + t - 1) / t).max(1);
        let th = ((self.doc.height as i32 + t - 1) / t).max(1);
        let mut set: std::collections::HashSet<Key> = std::collections::HashSet::with_capacity(keys.len() * 2);
        for &(x, y) in keys {
            let (mut minx, mut maxx, mut miny, mut maxy) = (t - 1, 0, t - 1, 0);
            let mut any = false;
            if let Some(m) = live.stroke.mask.tiles.get(&(x, y)) {
                for py in 0..t {
                    for px in 0..t {
                        if m.0[(py * t + px) as usize] == 0 {
                            continue;
                        }
                        any = true;
                        minx = minx.min(px);
                        maxx = maxx.max(px);
                        miny = miny.min(py);
                        maxy = maxy.max(py);
                    }
                }
            }
            if !any {
                // Для видеопамятного предпросмотра маски на CPU ещё нет — берём фактические
                // границы отпечатков, накопленные штрихом (а не всю плитку).
                if let Some(b) = live.stroke.live_tile_bbox((x, y)) {
                    minx = b[0].clamp(0, t - 1);
                    maxx = b[1].clamp(0, t - 1);
                    miny = b[2].clamp(0, t - 1);
                    maxy = b[3].clamp(0, t - 1);
                    if minx <= maxx && miny <= maxy {
                        any = true;
                    }
                }
            }
            if !any && live.stroke.plain_vram_active() && live.stroke.live_tile_bbox((x, y)).is_none() {
                // Вспомогательный сосед видеопамятного предпросмотра (например, край влажной
                // кисти): сам он не окрашен, поэтому расширять от него кольцо не нужно.
                set.insert((x, y));
                continue;
            }
            if !any {
                // Ключа нет ни в маске, ни в отпечатках — считаем изменённой всю плитку.
                minx = 0;
                maxx = t - 1;
                miny = 0;
                maxy = t - 1;
            }
            let gx0 = x * t + minx - reach;
            let gx1 = x * t + maxx + reach;
            let gy0 = y * t + miny - reach;
            let gy1 = y * t + maxy + reach;
            let tx0 = gx0.div_euclid(t).max(0);
            let tx1 = gx1.div_euclid(t).min(tw - 1);
            let ty0 = gy0.div_euclid(t).max(0);
            let ty1 = gy1.div_euclid(t).min(th - 1);
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    set.insert((tx, ty));
                }
            }
        }
        set.into_iter().collect()
    }

    fn invalidate(&mut self, keys: impl IntoIterator<Item = Key>) {
        // Во время GPU-мазка (и в его финальном кадре) показ ведёт видеокарта: CPU-очередь
        // не пополняем, только запоминаем устаревшие ключи. После пера CPU-тень не догоняем —
        // она пересчитается лениво, только когда GPU-показ придётся снять (внешняя правка/вид).
        let mut gpu_defer = self.gpu_live_active || self.gpu_live_end_frame;
        let mut expanded = false;
        let mut todo: Vec<Key> = keys.into_iter().collect();
        // Правка вне мазка (отмена/повтор, заливка, фильтр, смена свойств слоя…): если
        // стопка поддерживается GPU-шейдером и плитки видны, показываем результат тем же
        // GPU-проходом, что и кисть. Иначе прежний путь снимал GPU-показ и отправлял
        // устаревшие плитки в медленную CPU-очередь — отсюда были «квадраты» и лаги.
        if self.live.is_none() && !todo.is_empty() && self.gpu_live_edit_start(&mut todo) {
            gpu_defer = true;
            expanded = true;
        } else if self.live.is_some() && self.gpu_live_active && !todo.is_empty() {
            // Не-штриховая правка (отмена/повтор) при активном мазке: её плитки слоёв тоже
            // нужно принудительно обновить в атласе, иначе экран останется со старым кадром.
            self.gpu_live_note_edit_layers(&todo);
        }
        // Правка вне мазка: атлас слоёв на видеокарте мог устареть целиком; показ из GPU-плиток
        // снимаем, дальше обычный путь CPU сам пересчитает нужное.
        if !gpu_defer && self.live.is_none() {
            if self.gpu_live_hold {
                self.gpu_live_release_to_cpu();
            } else {
                // GPU-оверлеи (если идёт ленивый CPU-догон) снимаются по готовности плиток
                // в кадре, а не здесь — иначе до пересчёта показывалась бы устаревшая тень.
                gpu_live::invalidate_tiles();
                self.gpu_prewarm_keys.clear();
                self.gpu_prewarm_pos = 0;
                self.gpu_prewarm_level = u32::MAX;
                self.gpu_prewarm_displen = usize::MAX;
            }
        }
        // Содержимое изменилось: готовые карты других уровней LOD устаревают целиком
        // (они перестроятся фоном из обновлённого кэша).
        self.reset_pyramid();
        // Пространственные коррекции/эффекты (тени/обводка/кайма/«линии»/«детали»/«色散»)
        // выходят за границы изменённых плиток. Во время штриха расширяем по фактическому
        // покрытию мазка (середина плитки не трогает соседей), вне штриха — кольцом плиток.
        let reach = paint_core::document::spatial_reach_px(&self.doc.layers, (self.doc.width, self.doc.height));
        let n = if expanded {
            // gpu_live_edit_start уже расширил todo на кольцо reach — не расширяем второй раз.
            0
        } else if self.live.is_some() {
            if reach > 0 {
                todo = self.live_spatial_keys(&todo, reach);
            }
            0
        } else if reach > 0 {
            (reach + TILE as i32 - 1) / TILE as i32
        } else {
            0
        };
        let mut fresh = Vec::new();
        // Кольцо reach у края холста выходит за сетку документа: ключи вне 0..tw/0..th
        // не существуют (нет плитки и ячейки в chroma_grid) — отбрасываем их сразу, иначе
        // GPU-показ получает фиктивные ключи вроде (x, th) и падает по индексу.
        let dt = TILE as i32;
        let doc_tw = ((self.doc.width as i32 + dt - 1) / dt).max(1);
        let doc_th = ((self.doc.height as i32 + dt - 1) / dt).max(1);
        for key in todo {
            for dy in -n..=n {
                for dx in -n..=n {
                    let k = (key.0 + dx, key.1 + dy);
                    if k.0 < 0 || k.1 < 0 || k.0 >= doc_tw || k.1 >= doc_th {
                        continue;
                    }
                    if gpu_defer {
                        // `shown` не трогаем: экранная плитка считается готовой (её ведёт GPU),
                        // чтобы следующий мазок снова подхватился видеокартой.
                        self.full_tiles.remove(&k);
                        self.gpu_live_stale.insert(k);
                        if self.gpu_live_active {
                            let dk = self.disp_key(k);
                            if self.display.contains_key(&dk) {
                                self.gpu_live_dirty.entry(dk).or_default().insert(k);
                                if let Some(c) = &self.ctx {
                                    c.request_repaint();
                                }
                            }
                        }
                        continue;
                    }
                    self.clear_shown(k);
                    self.full_tiles.remove(&k);
                    // Правка вне окна: точки экрана пометим неготовыми, а счёт — когда
                    // панорама приведёт это место в вид. Иначе большая правка (заливка
                    // всего холста, фильтр) ставит в очередь десятки тысяч плиток.
                    if self.near_view(k) && self.queued.insert(k) {
                        fresh.push(k);
                    }
                }
            }
        }
        // свежие правки показываем первыми, из них первыми — видимые (каждая следующая
        // встаёт в начало очереди, поэтому видимые — в конец списка)
        fresh.sort_by_key(|k| self.tile_visible(*k));
        // большая правка разом (заливка, видимость слоя, кадр анимации) — показать целиком,
        // а не волной по плиткам; штрих правит понемногу и виден сразу
        // (пока что-то тащат мышью — перенос, трансформация — показывать по ходу)
        let dragging = self.ctx.as_ref().is_some_and(|c| c.input(|i| i.pointer.is_decidedly_dragging()));
        // Кисть держать кадр не должна: штрих обязан идти за пером каждый кадр, иначе
        // кажется, что программа тормозит, даже когда счёт успевает (кадры копятся в
        // «пачки» по 80 мс). Плитки штриха никогда не бывают прозрачными: маска и краска
        // ложатся в слой сразу, а новая экранная плитка сводится целиком (см. `render_pending`).
        if fresh.len() > 64 && !self.display.is_empty() && !dragging && self.live.is_none() {
            self.hold = Some(self.hold.unwrap_or_else(Instant::now));
        }
        for k in fresh {
            self.queue.push_front(k);
        }
    }

    /// Фоновая догрузка полноразмерных плиток всего холста в `full_tiles`.
    /// Возвращает true, если обход ещё не завершён и нужен следующий кадр.
    fn prefetch_full_tiles(&mut self, deadline: Instant, threads: usize) -> bool {
        let (tw, th) = ((self.doc.width as i32 + TILE - 1) / TILE, (self.doc.height as i32 + TILE - 1) / TILE);
        let total = (tw.max(0) as usize) * (th.max(0) as usize);
        // Кэш ограничен; для гигантских холстов фоновая догрузка всего не поместится и
        // начнёт вытеснять сама себя — такие догружаются видимой очередью.
        if tw <= 0 || th <= 0 || total > FULL_CACHE_TILES {
            return false;
        }
        let mut keys = Vec::new();
        let mut pos = self.prefetch_pos.min(total - 1);
        let mut scanned = 0usize;
        while scanned < total && keys.len() < 128 {
            if pos >= total {
                pos = 0;
            }
            let k = (pos as i32 % tw, pos as i32 / tw);
            pos += 1;
            scanned += 1;
            if !self.full_tiles.map.contains_key(&k) {
                keys.push(k);
            }
            if !keys.is_empty() && Instant::now() >= deadline {
                break;
            }
        }
        self.prefetch_pos = pos % total;
        let more = scanned < total;
        if keys.is_empty() {
            return more;
        }
        let doc = &self.doc;
        let mut dr = doc.display_render_with(self.render_adjusts.clone());
        // «小p» — холстовая текстура: в кэше храним базовые плитки без неё, а накладываем
        // при выводе (`canvas_paper_display_bytes`), чтобы смена её параметров не трогала кэш.
        dr.skip_canvas_paper = doc.canvas_paper_active();
        let done: Vec<(Key, std::sync::Arc<Vec<u8>>)> = if keys.len() < 2 {
            keys.iter().map(|k| (*k, std::sync::Arc::new(doc.render_tile_with(*k, &dr)))).collect()
        } else {
            paint_core::par::collect(keys.len(), |i| {
                let k = keys[i];
                (k, std::sync::Arc::new(doc.render_tile_with(k, &dr)))
            })
        };
        for (k, px) in done {
            self.full_tiles.insert(k, px);
        }
        more
    }

    /// Какие уровни LOD имеет смысл держать готовой пирамидой всего холста: от самых
    /// крупных плиток (сильное уменьшение) к более подробным, пока суммарное число
    /// экранных плиток укладывается в бюджет памяти.
    fn pyramid_target_levels(&self) -> Vec<u32> {
        const PYRAMID_BUDGET: usize = 384;
        let (tw, th) = ((self.doc.width as i32 + TILE - 1) / TILE, (self.doc.height as i32 + TILE - 1) / TILE);
        if tw <= 0 || th <= 0 || (tw as usize) * (th as usize) > FULL_CACHE_TILES {
            return Vec::new();
        }
        let mut budget = PYRAMID_BUDGET;
        let mut plan = Vec::new();
        for level in (0..=6u32).rev() {
            let span = (DT as i64) << level;
            let nx = ((self.doc.width as i64 + span - 1) / span).max(1) as usize;
            let ny = ((self.doc.height as i64 + span - 1) / span).max(1) as usize;
            let n = nx * ny;
            if n > budget {
                break;
            }
            plan.push(level);
            budget -= n;
        }
        plan
    }

    /// Шаг фоновой сборки пирамиды экранных плиток всех LOD из полноразмерного кэша.
    /// Возвращает true, если пирамида ещё строится и нужен следующий кадр.
    fn pyramid_step(&mut self, deadline: Instant, threads: usize) -> bool {
        if !self.pyramid_initialized {
            self.pyramid_plan = self.pyramid_target_levels();
            self.pyramid_slot = 0;
            self.pyramid_pos = 0;
            self.pyramid_initialized = true;
        }
        if self.pyramid_slot >= self.pyramid_plan.len() {
            return false;
        }
        let (tw, th) = ((self.doc.width as i32 + TILE - 1) / TILE, (self.doc.height as i32 + TILE - 1) / TILE);
        let total = (tw.max(0) as usize) * (th.max(0) as usize);
        if total == 0 {
            return false;
        }
        while self.pyramid_slot < self.pyramid_plan.len() && Instant::now() < deadline {
            let level = self.pyramid_plan[self.pyramid_slot];
            let start = self.pyramid_pos.min(total);
            let end = (start + 256).min(total);
            let mut source: Vec<(Key, std::sync::Arc<Vec<u8>>)> = Vec::with_capacity(end - start);
            let mut missing = false;
            for i in start..end {
                let k = (i as i32 % tw, i as i32 / tw);
                match self.full_tiles.get(k) {
                    Some(px) => source.push((k, px)),
                    None => {
                        missing = true;
                        break;
                    }
                }
            }
            if missing {
                // Полноразмерный кэш ещё не полон по этому месту — сначала догрузит его prefetch.
                self.prefetch_pos = 0;
                return true;
            }
            let doc = &self.doc;
            let canvas_on = doc.canvas_paper_active();
            let decode_base = |k: Key, px: &[u8]| -> Vec<Color32> {
                if canvas_on {
                    let full = doc.canvas_paper_display_bytes(k, px);
                    decode_tile_level(&full, level)
                } else {
                    decode_tile_level(px, level)
                }
            };
            let blocks: Vec<(Key, Vec<Color32>)> = if source.len() < 2 {
                source.iter().map(|(k, px)| (*k, decode_base(*k, px.as_slice()))).collect()
            } else {
                paint_core::par::collect(source.len(), |i| {
                    let (k, px) = &source[i];
                    (*k, decode_base(*k, px.as_slice()))
                })
            };
            if level == self.disp_level {
                for (k, block) in blocks {
                    insert_display_block(&mut self.display, level, k, &block);
                }
            } else {
                let map = self.level_maps.entry(level).or_default();
                for (k, block) in blocks {
                    insert_display_block(map, level, k, &block);
                }
            }
            self.pyramid_pos = end;
            if end >= total {
                self.pyramid_slot += 1;
                self.pyramid_pos = 0;
            }
        }
        self.pyramid_slot < self.pyramid_plan.len()
    }

    fn has_gpu_overlays(&self) -> bool {
        self.display.values().any(|t| t.gpu.is_some())
            || self.level_maps.values().any(|m| m.values().any(|t| t.gpu.is_some()))
    }

    fn clear_gpu_overlays(&mut self) {
        for t in self.display.values_mut() {
            t.gpu = None;
        }
        for m in self.level_maps.values_mut() {
            for t in m.values_mut() {
                t.gpu = None;
            }
        }
    }

    fn gpu_live_reset(&mut self) {
        paint_core::tip_gpu::set_live_preview(false);
        self.gpu_live_active = false;
        self.gpu_live_end_frame = false;
        self.gpu_live_hold = false;
        self.gpu_live_stale.clear();
        self.gpu_live_preview_keys.clear();
        self.gpu_live_layer_keys.clear();
        self.gpu_live_dirty.clear();
        self.gpu_prewarm_keys.clear();
        self.gpu_prewarm_pos = 0;
        self.gpu_prewarm_level = u32::MAX;
        self.gpu_prewarm_displen = usize::MAX;
        gpu_live::chroma_cache_clear();
    }

    /// Вернуть плитки обычного видеопамятного штриха на процессор, если GPU-показ сняли
/// посреди мазка (смена вида/слоя/настройки показа): CPU должен рисовать актуальные пиксели.
    fn flush_live_plain_preview(&mut self) {
        let keys = if let Some(live) = self.live.as_mut() {
            let mut keys = self.doc.flush_plain_preview(live);
            if keys.is_empty() && live.stroke.mixed_live_active() {
                keys = self.doc.flush_mixed_preview(live);
            }
            keys
        } else {
            Vec::new()
        };
        if !keys.is_empty() {
            self.invalidate(keys);
        }
    }

    /// Снять GPU-показ и вернуть устаревшие плитки в обычную CPU-очередь. Вызывается только
    /// когда GPU-плитки больше нельзя держать (внешняя правка, смена вида/слоя, сбой синка),
    /// но не после обычного мазка.
    fn gpu_live_release_to_cpu(&mut self) {
        paint_core::tip_gpu::set_live_preview(false);
        let stale = std::mem::take(&mut self.gpu_live_stale);
        self.gpu_live_active = false;
        self.gpu_live_end_frame = false;
        self.gpu_live_hold = false;
        self.gpu_live_preview_keys.clear();
        self.gpu_live_layer_keys.clear();
        self.gpu_live_dirty.clear();
        let mut fresh = Vec::new();
        for k in stale {
            self.clear_shown(k);
            self.full_tiles.remove(&k);
            if self.near_view(k) && self.queued.insert(k) {
                fresh.push(k);
            }
        }
        fresh.sort_by_key(|k| self.tile_visible(*k));
        for k in fresh {
            self.queue.push_front(k);
        }
        // GPU-оверлеи снимаем не здесь, а по мере готовности CPU-текстур в кадре:
        // иначе до окончания ленивого пересчёта показывалась бы устаревшая CPU-тень.
        gpu_live::invalidate_tiles();
        self.gpu_prewarm_keys.clear();
        self.gpu_prewarm_pos = 0;
        self.gpu_prewarm_level = u32::MAX;
        self.gpu_prewarm_displen = usize::MAX;
        self.filled_view = None;
        if !self.queue.is_empty() {
            if let Some(c) = &self.ctx {
                c.request_repaint();
            }
        }
    }

    fn gpu_live_eligible(&self, live: &LiveStroke) -> bool {
        // Смешивающие/влажные кисти тоже пишут готовые плитки активного слоя в документ
        // каждый кадр — путь показа тот же, поэтому GPU-сведение им тоже доступно.
        let _ = live;
        self.gpu_live_eligible_view()
    }

    /// Перевести отмену/повтор последнего действия в GPU-показ, пока он ещё удерживается
    /// после мазка: синхронизируем изменённые плитки слоёв и за один GPU-проход обновляем
    /// экранные плитки, не отправляя их в медленную CPU-очередь Details.
    /// Возвращает true, если действие пойдёт через GPU (ключи дополняются соседями
    /// пространственных коррекций).
    fn gpu_live_edit_start(&mut self, keys: &mut Vec<Key>) -> bool {
        if keys.is_empty() || self.live.is_some() {
            return false;
        }
        if !gpu_live::ready() || std::env::var("PAINT_GPU_LIVE").as_deref() == Ok("off") {
            return false;
        }
        let Some((_, stack, _)) = self.doc.gpu_stack_with(self.render_adjusts.as_deref()) else {
            return false;
        };
        let layers: Vec<u64> = stack
            .iter()
            .flat_map(|op| match op {
                paint_core::document::GpuOp::Layer(l, _, _) => vec![l.uid],
                paint_core::document::GpuOp::ClipGroup { base, clips, .. } => {
                    let mut v = vec![base.uid];
                    v.extend(clips.iter().map(|c| c.layer.uid));
                    v
                }
                _ => Vec::new(),
            })
            .collect();
        if layers.is_empty() || self.display.is_empty() || !self.view_disp_ready() {
            return false;
        }
        // Пространственные коррекции/эффекты читают соседние плитки в пределах пиксельного
        // запаса. Расширяем ключи на кольцо плиток (а не на `reach` плиток!), и только
        // реальные изменённые ключи отдаём на загрузку в атлас слоёв.
        let original: Vec<Key> = keys.clone();
        let canvas = (self.doc.width, self.doc.height);
        let reach = gpu_live::spatial_margin(&stack, (canvas.0 as i32, canvas.1 as i32))
            .max(paint_core::document::spatial_reach_px(&self.doc.layers, canvas));
        if reach > 0 && keys.len() <= 4096 {
            let ring = (reach + TILE as i32 - 1) / TILE as i32;
            let t = TILE as i32;
            let tw = ((self.doc.width as i32 + t - 1) / t).max(1);
            let th = ((self.doc.height as i32 + t - 1) / t).max(1);
            let mut set: std::collections::HashSet<Key> = std::collections::HashSet::with_capacity(keys.len() * 4);
            for &(x, y) in &original {
                for dy in -ring..=ring {
                    for dx in -ring..=ring {
                        let k = (x + dx, y + dy);
                        if k.0 >= 0 && k.1 >= 0 && k.0 < tw && k.1 < th {
                            set.insert(k);
                        }
                    }
                }
            }
            keys.clear();
            keys.extend(set);
        }
        // Если изменения целиком вне видимого окна, GPU-сведение нечего показывать —
        // пусть сработает обычный CPU-путь (он отложит плитки до панорамы).
        if !keys.iter().any(|&k| self.display.contains_key(&self.disp_key(k))) {
            return false;
        }
        self.gpu_live_active = true;
        self.gpu_live_end_frame = true;
        for uid in layers {
            self.gpu_live_layer_keys.entry(uid).or_default().extend(original.iter().copied());
        }
        self.gpu_live_note_dirty(keys);
        true
    }

    /// Готов ли GPU-показ для текущего вида (без привязки к обычному штриху): им пользуется
    /// и «Пластика», которая иначе пересчитывала бы правки на CPU.
    fn gpu_live_eligible_view(&self) -> bool {
        gpu_live::ready()
            && std::env::var("PAINT_GPU_LIVE").as_deref() != Ok("off")
            && self
                .doc
                .gpu_stack_with(self.render_adjusts.as_deref())
                .is_some()
    }

    /// Разрешить обычному штриху копить покрытие и показ прямо в видеопамяти (без возврата
    /// плиток на процессор каждый кадр) — только если кадр действительно рисует GPU-показ.
    fn live_preview_set(&mut self, live: &LiveStroke) {
        // Условие должно совпадать с gpu_live_note: иначе штрих копит предпросмотр в
        // видеопамяти, когда GPU-показ ещё не включён, и плитки экрана расходятся.
        let on = self.gpu_live_active
            || (self.gpu_live_eligible(live)
                && !self.display.is_empty()
                && self.view_disp_ready()
                && std::env::var("PAINT_GPU_LIVE").as_deref() != Ok("off"));
        if !on {
            self.gpu_live_preview_keys.clear();
        }
        paint_core::tip_gpu::set_live_preview(on);
    }

    /// Зарегистрировать изменённые плитки слоёв для не-штриховой правки (отмена/повтор/фильтр),
    /// даже если GPU-показ уже активен другим кадром: иначе sync обновит экран без новых плиток.
    fn gpu_live_note_edit_layers(&mut self, original: &[Key]) {
        if original.is_empty() || !self.gpu_live_active {
            return;
        }
        let Some((_, stack, _)) = self.doc.gpu_stack_with(self.render_adjusts.as_deref()) else { return };
        let mut layers: Vec<u64> = Vec::new();
        for op in stack.iter() {
            match op {
                paint_core::document::GpuOp::Layer(l, _, _) => layers.push(l.uid),
                paint_core::document::GpuOp::ClipGroup { base, clips, .. } => {
                    layers.push(base.uid);
                    layers.extend(clips.iter().map(|c| c.layer.uid));
                }
                _ => {}
            }
        }
        for uid in layers {
            self.gpu_live_layer_keys.entry(uid).or_default().extend(original.iter().copied());
        }
    }

    fn gpu_live_note_layer(&mut self, uid: u64, keys: &[Key]) {
        if !self.gpu_live_active || keys.is_empty() {
            return;
        }
        self.gpu_live_layer_keys.entry(uid).or_default().extend(keys.iter().copied());
        self.gpu_live_note_dirty(keys);
    }

    /// Пометить готовые экранные плитки к пересчёту на видеокарте, не меняя атлас слоёв
    /// (например, соседям «линий», у которых меняется поле у края плитки).
    fn gpu_live_note_dirty(&mut self, keys: &[Key]) {
        if !self.gpu_live_active || keys.is_empty() {
            return;
        }
        let mut added = false;
        for &k in keys {
            let dk = self.disp_key(k);
            if self.display.contains_key(&dk) {
                self.gpu_live_dirty.entry(dk).or_default().insert(k);
                added = true;
            }
        }
        if added {
            // Новые данные появятся в prepare callback'е, поэтому нужен кадр.
            if let Some(c) = &self.ctx {
                c.request_repaint();
            }
        }
    }

    fn gpu_live_note(&mut self, live: &LiveStroke, keys: &[Key]) {
        if !self.gpu_live_active {
            if !self.gpu_live_eligible(live)
                || self.display.is_empty()
                || !self.view_disp_ready()
                || std::env::var("PAINT_GPU_LIVE").as_deref() == Ok("off")
            {
                return;
            }
            if std::env::var("PAINT_GPU_LIVE_DEBUG").as_deref() == Ok("1") {
                dlog::line(String::from("gpu_live: on"));
            }
            self.gpu_live_active = true;
            paint_core::tip_gpu::set_live_preview(true);
            // Если предпросмотр уже успел накопиться в видеопамяти до включения показа,
            // досинхронизируем все его плитки, иначе ранняя часть штриха останется старой.
            if (live.stroke.plain_vram_active() || live.stroke.mixed_live_active()) && paint_core::tip_gpu::live_preview() {
                let old_keys = live.stroke.live_preview_keys();
                if !old_keys.is_empty() {
                    self.gpu_live_preview_keys.extend(old_keys.iter().copied());
                    if let Some(uid) = self.doc.layer(&live.path).map(|l| l.uid) {
                        self.gpu_live_note_layer(uid, &old_keys);
                    }
                }
            }
        }
        let Some(uid) = self.doc.layer(&live.path).map(|l| l.uid) else { return };
        if (live.stroke.plain_vram_active() || live.stroke.mixed_live_active()) && paint_core::tip_gpu::live_preview() {
            self.gpu_live_preview_keys.extend(keys.iter().copied());
        }
        self.gpu_live_note_layer(uid, keys);
    }

    /// Заранее поднять в атлас плитки слоёв видимой области, пока пользователь не рисует:
/// тогда первый кадр мазка не тратит время на загрузку неподвижных слоёв.
    fn gpu_live_prewarm(&mut self) {
        if self.gpu_live_active
            || self.gpu_live_hold
            || self.live.is_some()
            || !gpu_live::ready()
            || std::env::var("PAINT_GPU_LIVE").as_deref() == Ok("off")
            || self.display.is_empty()
            || !self.view_disp_ready()
        {
            return;
        }
        let level = self.disp_level;
        let dlen = self.display.len();
        if self.gpu_prewarm_level != level || self.gpu_prewarm_displen != dlen {
            self.gpu_prewarm_level = level;
            self.gpu_prewarm_displen = dlen;
            self.gpu_prewarm_pos = 0;
            self.gpu_prewarm_keys.clear();
            let (dtw, dth) = ((self.doc.width as i32 + TILE - 1) / TILE, (self.doc.height as i32 + TILE - 1) / TILE);
            let per = SUB << level;
            for &(dx, dy) in self.display.keys() {
                for j in 0..per {
                    for i in 0..per {
                        let k = (dx * per + i, dy * per + j);
                        if k.0 < 0 || k.1 < 0 || k.0 >= dtw || k.1 >= dth {
                            continue;
                        }
                        self.gpu_prewarm_keys.push(k);
                    }
                }
            }
        }
        if self.gpu_prewarm_pos >= self.gpu_prewarm_keys.len() {
            return;
        }
        let Some((_bg, stack, _isolate)) = self.doc.gpu_stack_with(self.render_adjusts.as_deref()) else {
            return;
        };
        let resources = gpu_live::atlas_resources(&stack);
        let doc_tiles = gpu_live::doc_tile_count(&self.doc);
        let keys = &self.gpu_prewarm_keys;
        let start = self.gpu_prewarm_pos;
        let t0 = Instant::now();
        let mut pos = start;
        let done_all = gpu_live::with_state(|st| {
            if !st.ensure_atlas(doc_tiles, resources) {
                return false;
            }
            st.step();
            let layers: Vec<(u64, &paint_core::layer::Layer)> = stack
                .iter()
                .flat_map(|op| match op {
                    paint_core::document::GpuOp::Layer(l, _, _) => vec![(l.uid, *l)],
                    paint_core::document::GpuOp::ClipGroup { base, clips, .. } => {
                        let mut v = vec![(base.uid, *base)];
                        v.extend(clips.iter().map(|c| (c.layer.uid, c.layer)));
                        v
                    }
                    _ => Vec::new(),
                })
                .collect();
            while pos < keys.len() && t0.elapsed() < Duration::from_millis(10) {
                let k = keys[pos];
                for &(uid, l) in &layers {
                    st.ensure_tile(uid, k, l.pixels.tiles.get(&k));
                }
                pos += 1;
            }
            pos >= keys.len()
        })
        .unwrap_or(false);
        self.gpu_prewarm_pos = pos;
        if std::env::var("PAINT_GPU_LIVE_DEBUG").as_deref() == Ok("1") && pos > start {
            if done_all || pos / 512 != start / 512 {
                eprintln!("gpu_live prewarm: {}/{} ключей", pos, keys.len());
            }
        }
        if !done_all {
            if let Some(c) = &self.ctx {
                c.request_repaint();
            }
        }
    }

    /// Свести изменившиеся экранные плитки мазка силами видеокарты. Возвращает true, если
    /// в кадр добавлен callback, который выполнит команды до основного прохода egui.
    fn gpu_live_sync(&mut self, options: egui::TextureOptions) -> bool {
        let sync_stack0 = Instant::now();
        if self.doc.gpu_stack_with(self.render_adjusts.as_deref()).is_none() {
            if self.gpu_live_active && self.liquify_session.as_ref().is_some_and(|s| s.live_pending()) {
                self.liquify_finish_live();
            }
            if self.live.as_ref().is_some_and(|l| l.stroke.plain_vram_active() || l.stroke.mixed_live_active()) {
                self.flush_live_plain_preview();
            }
            self.gpu_live_release_to_cpu();
            return false;
        }
        let Some((bg, stack, isolate)) = self.doc.gpu_stack_with(self.render_adjusts.as_deref()) else {
            return false;
        };
        let stack_t = sync_stack0.elapsed();
        let sync_t0 = Instant::now();
        let dirty_any = !self.gpu_live_dirty.is_empty();
        let dirty = std::mem::take(&mut self.gpu_live_dirty);
        let layer_keys = std::mem::take(&mut self.gpu_live_layer_keys);
        let level = self.disp_level;
        let preview_uid = self.live.as_ref().and_then(|l| {
            if (l.stroke.plain_vram_active() || l.stroke.mixed_live_active()) && paint_core::tip_gpu::live_preview() {
                self.doc.layer(&l.path).map(|lay| lay.uid)
            } else {
                None
            }
        });
        let mut dropped_dirty: Vec<(Key, std::collections::HashSet<Key>)> = Vec::new();
        let preview_all: std::collections::HashSet<Key> = if preview_uid.is_some() {
            self.gpu_live_preview_keys.clone()
        } else {
            std::collections::HashSet::new()
        };
        let doc = &self.doc;
        let display = &mut self.display;
        let has_pending = gpu_live::with_state(|st| {
            let resources = gpu_live::atlas_resources(&stack);
            if !st.ensure_atlas(gpu_live::doc_tile_count(doc), resources) {
                return false;
            }
            let t_atlas = sync_t0.elapsed();
            st.step();
            let mut n_force = 0usize;
            let mut preview_keys: std::collections::HashSet<Key> = std::collections::HashSet::new();
            let mut preview_changed: std::collections::HashSet<Key> = std::collections::HashSet::new();
            let mut copies: Vec<(Key, u32)> = Vec::new();
            for (uid, keys) in &layer_keys {
                let layer = stack.iter().find_map(|op| match op {
                    paint_core::document::GpuOp::Layer(l, _, _) if l.uid == *uid => Some(*l),
                    paint_core::document::GpuOp::ClipGroup { base, clips, .. } => {
                        if base.uid == *uid {
                            Some(*base)
                        } else {
                            clips.iter().find(|c| c.layer.uid == *uid).map(|c| c.layer)
                        }
                    }
                    _ => None,
                });
                for k in keys {
                    if Some(*uid) == preview_uid && preview_all.contains(k) {
                        if let Some(slot) = st.ensure_preview_tile(*uid, *k) {
                            preview_keys.insert(*k);
                            preview_changed.insert(*k);
                            copies.push((*k, slot));
                        }
                    } else if let Some(l) = layer {
                        st.force_tile(l.uid, *k, l.pixels.tiles.get(k));
                        // Содержимое этой плитки изменилось: в быстром кэше «色散» сбрасываем
                        // только её слот, остальные соседние плитки остаются готовыми.
                        preview_changed.insert(*k);
                        n_force += 1;
                    }
                }
            }
            let t_force = sync_t0.elapsed();
            let paper_fx = doc.canvas_paper_fx();
            let stack_adjust = doc.has_adjust_layer();
            let post = doc.gpu_live_post(stack_adjust);
            st.set_params(bg, &stack, isolate, (doc.width as i32, doc.height as i32), paper_fx.as_ref(), post);
            if gpu_live::stack_needs_chain(&stack, (doc.width as i32, doc.height as i32)) {
                let (w, h) = (doc.width as i32, doc.height as i32);
                let mut targets: Vec<(std::sync::Arc<gpu_live::GpuTileInner>, (i32, i32), Vec<Key>)> = Vec::new();
                for (dk, keys) in dirty {
                    let Some(tile) = display.get_mut(&dk) else { dropped_dirty.push((dk, keys)); continue };
                    if tile.gpu.as_ref().is_some_and(|g| g.options != options) {
                        return false;
                    }
                    if tile.gpu.is_none() {
                        if tile.texture.is_none() && !Self::tile_ready(tile, dk, level, w, h) {
                            dropped_dirty.push((dk, keys));
                            continue;
                        }
                        let Some(gt) = st.new_display_tile(&tile.pixels, options) else { return false };
                        tile.gpu = Some(gt);
                    }
                    let inner = tile.gpu.as_ref().unwrap().inner();
                    targets.push((inner, dk, keys.into_iter().collect()));
                }
                st.set_preview_copies(copies);
                if let Some(ok) = gpu_live::render_live_chroma_fast(
                    st,
                    doc,
                    &stack,
                    level,
                    &targets,
                    preview_uid,
                    &preview_all,
                    &preview_changed,
                ) {
                    return ok;
                }
                return gpu_live::render_live_chain(
                    st,
                    doc,
                    &stack,
                    level,
                    &targets,
                    preview_uid,
                    &preview_all,
                );
            }
            let mut entries: Vec<[u32; 8]> = Vec::new();
            let mut la_keys: Vec<Key> = Vec::new();
            let mut la_slots: Vec<Vec<u32>> = Vec::new();
            let mut la_map: std::collections::HashMap<Key, u32> = std::collections::HashMap::new();
            let mut det_keys: Vec<Key> = Vec::new();
            let mut det_slots: Vec<Vec<u32>> = Vec::new();
            let mut det_map: std::collections::HashMap<Key, u32> = std::collections::HashMap::new();
            let mut instances: Vec<[u32; 8]> = Vec::new();
            let mut passes: Vec<(std::sync::Arc<gpu_live::GpuTileInner>, usize, usize)> = Vec::new();
            let mut n_new = 0usize;
            let mut n_ensure = 0usize;
            let mut n_new_tiles = 0usize;
            let t_new_tex = std::cell::Cell::new(std::time::Duration::ZERO);
            let cs = 64i32 >> level;
            let (w, h) = (doc.width as i32, doc.height as i32);
            for (dk, keys) in dirty {
                let Some(tile) = display.get_mut(&dk) else { dropped_dirty.push((dk, keys)); continue };
                if tile.gpu.as_ref().is_some_and(|g| g.options != options) {
                    // Фильтр сменился у GPU-текстуры, в которой есть правки только с видеокарты:
                    // пересоздавать её из устаревшей CPU-тени нельзя — уходим на CPU-догон.
                    return false;
                }
                if tile.gpu.is_none() {
                    if tile.texture.is_none() && !Self::tile_ready(tile, dk, level, w, h) {
                        dropped_dirty.push((dk, keys));
                        continue;
                    }
                    let tnt = Instant::now();
                    let Some(gt) = st.new_display_tile(&tile.pixels, options) else { return false };
                    t_new_tex.set(t_new_tex.get() + tnt.elapsed());
                    n_new_tiles += 1;
                    tile.gpu = Some(gt);
                }
                let inner = tile.gpu.as_ref().unwrap().inner();
                let inst_start = instances.len();
                for &k in &keys {
                    let start = entries.len();
                    for (si, op) in stack.iter().enumerate() {
                        let Some(adj) = gpu_live::op_adj(op) else { continue };
                        let mask = st.ensure_mask(adj.uid, k, adj.mask);
                        let (kx, ky) = (k.0 as u32, k.1 as u32);
                        let mode = adj.mode;
                        let opb = adj.opacity.to_bits();
                        match op {
                            paint_core::document::GpuOp::Layer(l, lmode, loper) => {
                                let slot = if Some(l.uid) == preview_uid && preview_keys.contains(&k) {
                                    st.ensure_preview_tile(l.uid, k)
                                } else {
                                    st.ensure_tile(l.uid, k, l.pixels.tiles.get(&k))
                                };
                                if let Some(slot) = slot {
                                    n_ensure += 1;
                                    entries.push([slot, *lmode, loper.to_bits(), 0, kx, ky, mask, 0]);
                                }
                            }
                            paint_core::document::GpuOp::Brightness { .. } => {
                                entries.push([u32::MAX, mode, opb, gpu_live::bc_slot_of(&stack, si), kx, ky, mask, gpu_live::param_base_of(&stack, si)]);
                            }
                            paint_core::document::GpuOp::Curves { .. } => {
                                entries.push([u32::MAX - 1, mode, opb, gpu_live::curves_slot_of(&stack, si), kx, ky, mask, 0]);
                            }
                            paint_core::document::GpuOp::Cmyk(..) => {
                                let base = gpu_live::param_base_of(&stack, si);
                                entries.push([u32::MAX - 2, mode, opb, base, kx, ky, mask, 0]);
                            }
                            paint_core::document::GpuOp::Halftone(..) => {
                                let base = gpu_live::param_base_of(&stack, si);
                                entries.push([u32::MAX - 3, mode, opb, base, kx, ky, mask, 0]);
                            }
                            paint_core::document::GpuOp::LineArt(..) => {
                                let idx = if let Some(&i) = la_map.get(&k) {
                                    i
                                } else {
                                    let slots = gpu_live::below_slots_for_key(
                                        st, &stack, si, k, (w, h), preview_uid, &preview_keys,
                                    );
                                    let i = la_keys.len() as u32;
                                    la_keys.push(k);
                                    la_slots.push(slots);
                                    la_map.insert(k, i);
                                    i
                                };
                                entries.push([u32::MAX - 4, mode, opb, idx, kx, ky, mask, 0]);
                            }
                            paint_core::document::GpuOp::Details(..) => {
                                let idx = if let Some(&i) = det_map.get(&k) {
                                    i
                                } else {
                                    let slots = gpu_live::below_slots_for_key(
                                        st, &stack, si, k, (w, h), preview_uid, &preview_keys,
                                    );
                                    let i = det_keys.len() as u32;
                                    det_keys.push(k);
                                    det_slots.push(slots);
                                    det_map.insert(k, i);
                                    i
                                };
                                let base = gpu_live::param_base_of(&stack, si);
                                entries.push([u32::MAX - 5, mode, opb, idx, kx, ky, mask, base]);
                            }
                            paint_core::document::GpuOp::Point { .. } => {
                                let base = gpu_live::param_base_of(&stack, si);
                                entries.push([u32::MAX - 7, mode, opb, base, kx, ky, mask, 0]);
                            }
                            paint_core::document::GpuOp::Chroma { .. } => {}
                            paint_core::document::GpuOp::ClipGroup { .. } => {}
                        }
                    }
                    if entries.len() == start {
                        entries.push([u32::MAX - 6, 0, 0, 0, k.0 as u32, k.1 as u32, 0, 0]);
                    }
                    let count = entries.len() - start;
                    let (ox, oy) = gpu_live::key_origin(k, dk, level);
                    if ox < 0 || oy < 0 || ox + cs > 256 || oy + cs > 256 {
                        continue;
                    }
                    instances.push(gpu_live::instance(start, count, ox, oy, level));
                }
                let count = instances.len() - inst_start;
                if count > 0 {
                    passes.push((inner, inst_start, count));
                }
            }
            let (npass, ninst, nent) = (passes.len(), instances.len(), entries.len());
            gpu_live::set_lineart_keys(st, la_keys, la_slots);
            gpu_live::set_details_keys(st, det_keys, det_slots);
            st.set_preview_copies(copies);
            let has = st.submit(entries, instances, passes);
            let dbg = std::env::var("PAINT_GPU_LIVE_DEBUG").as_deref() == Ok("1");
            if dbg {
                let (slots_n, pages_n) = gpu_live::debug_upload_stats(st);
                dlog::line(format!(
                    "gpu_live: {} экр.плиток, {} инст., {} записей, has={} | {}x{} слоты={} стр={} стек {:?} atlas {:?} force {:?}({}) ensure {} newtiles {} {:?} total {:?}",
                    npass, ninst, nent, has, doc.width, doc.height, slots_n, pages_n, stack_t, t_atlas, t_force - t_atlas, n_force, n_ensure, n_new_tiles, t_new_tex.get(), sync_t0.elapsed()
                ));
            }
            has
        })
        .unwrap_or(false);
        // Пропущенные в этом кадре экранные плитки (ещё не готовы / текстура исчезла) нельзя
        // выбрасывать: возвращаем их в очередь грязных, иначе они навсегда остаются дырами.
        if has_pending && !dropped_dirty.is_empty() {
            for (dk, keys) in dropped_dirty.drain(..) {
                self.gpu_live_dirty.entry(dk).or_default().extend(keys);
            }
            if let Some(c) = &self.ctx {
                c.request_repaint();
            }
        }
        // Синк не смог отрисовать изменившиеся экранные плитки — не оставляем старый GPU-показ
        // без финальных пикселей: возвращаем устаревшие ключи в CPU-очередь.
        if dirty_any && !has_pending {
            if self.gpu_live_active && self.liquify_session.as_ref().is_some_and(|s| s.live_pending()) {
                self.liquify_finish_live();
            }
            if preview_uid.is_some() {
                self.flush_live_plain_preview();
            }
            self.gpu_live_release_to_cpu();
            return false;
        }
        if self.gpu_live_end_frame {
            self.gpu_live_active = false;
            self.gpu_live_end_frame = false;
            paint_core::tip_gpu::set_live_preview(false);
            // Обычный конец мазка: GPU-плитки остаются показом, CPU-тень не догоняем.
            if has_pending || self.has_gpu_overlays() {
                self.gpu_live_hold = true;
            }
        }
        has_pending
    }

    /// Пересчитывает часть ожидающих плиток, не дольше `budget`.
    fn render_pending(&mut self, budget: Duration) {
        self.render_pending_ex(budget, true);
    }

    /// `allow_idle = false` — только очередь видимых/правленых плиток, без фоновой
    /// догрузки всего холста и пирамиды (вызывается прямо в кадре смены масштаба).
    fn render_pending_ex(&mut self, budget: Duration, allow_idle: bool) {
        // Во время мазка показ ведёт видеокарта; после него GPU-плитки остаются на экране,
        // а CPU-тень не догоняется (пересчитается лениво при снятии GPU-показа).
        if self.gpu_live_active {
            return;
        }
        if self.gpu_live_hold && self.queue.is_empty() {
            return;
        }
        let prof_on = std::env::var_os("PAINT_TILE_PROF").is_some();
        if prof_on {
            let _ = paint_core::document::prof::dump(true);
        }
        let started = Instant::now();
        let dbg_perf = paint_core::debug_timing();
        let (mut dbg_batches, mut dbg_tiles) = (0usize, 0usize);
        let (w, h) = (self.doc.width as i32, self.doc.height as i32);
        let threads = paint_core::threads();
        // Оценка времени на плитку (с учётом параллельности): по ней размер пачки
        // подбирается под остаток бюджета, чтобы один кадр не блокировался на десятки мс.
        let mut est: Option<f64> = None;
        loop {
            let elapsed = started.elapsed();
            if !self.queue.is_empty() && elapsed >= budget {
                break;
            }
            // пачка плиток — по нескольку на поток; свежие правки стоят в начале очереди
            let mut batch = Vec::new();
            let canvas_on = self.doc.canvas_paper_active();
            let live_stack = self.doc.gpu_stack_with(self.render_adjusts.as_deref());
            let live_spatial = live_stack.as_ref().is_some_and(|(_, st, _)| {
                st.iter().any(|op| !matches!(op, paint_core::document::GpuOp::Layer(..)))
                    || gpu_live::stack_needs_chain(st, (self.doc.width as i32, self.doc.height as i32))
            });
            // Общий GPU-сводчик шейдера живого показа умеет печатные коррекции, «детали»,
            // «小p»-текстуру и прозрачный холст. При них старый CPU/композит-путь слишком
            // медленный (и при «小p» вообще отключался) — считаем пачку на видеокарте.
            let use_live_gpu = gpu_live::ready() && live_stack.is_some() && (canvas_on || live_spatial);
            let use_gpu = !use_live_gpu && self.gpu_race.wanted(self.queue.len()) && !canvas_on;
            let base = if use_gpu || use_live_gpu {
                gpu_composite::BATCH
            } else if self.queue.len() >= gpu_composite::MIN_QUEUE {
                (threads * 4).max(256)
            } else {
                threads * 4
            };
            let want = if use_gpu || use_live_gpu {
                base
            } else if let Some(e) = est {
                let remain = budget.saturating_sub(elapsed).as_secs_f64();
                ((remain / e.max(1e-9)) as usize).max(threads).min(base)
            } else if self.doc.gpu_stack().is_none() {
                // тяжёлый случай (коррекции, стили, маски): первая пачка маленькая,
                // дальше размер подстроится по замеру
                threads * 4
            } else {
                base
            };
            while batch.len() < want {
                let Some(key) = self.queue.pop_front() else { break };
                self.queued.remove(&key);
                if key.0 < 0 || key.1 < 0 || key.0 * TILE >= w || key.1 * TILE >= h {
                    continue;
                }
                // памяти под экранные плитки больше нормы — далёкое от вида не считать: его
                // плитка выбрасывается и пересчитается, когда станет видна
                if self.display.len() > DISPLAY_BUDGET && !self.near_view(key) {
                    let dk = self.disp_key(key);
                    self.display.remove(&dk);
                    self.disp_evicted.insert(dk);
                    continue;
                }
                batch.push(key);
            }
            if batch.is_empty() {
                self.render_adjusts = None;
                if dbg_perf {
                    eprintln!("render_pending: batches={} tiles={} {:.2} ms", dbg_batches, dbg_tiles, started.elapsed().as_secs_f64() * 1000.0);
                }
                if let Some(t) = self.timing.take() {
                    eprintln!("timing: холст {}×{} показан целиком за {:.2} с", w, h, t.elapsed().as_secs_f32());
                }
                break;
            }
            dbg_batches += 1;
            dbg_tiles += batch.len();
            let level = self.disp_level;
            let doc = &self.doc;
            let mut dr = doc.display_render_with(self.render_adjusts.clone());
            dr.skip_canvas_paper = canvas_on;
            let chunk = batch.len().div_ceil(threads);
            // Полноразмерные RGBA: сначала из кэша (переход между уровнями LOD и возврат
            // масштаба не пересчитывают уже сведённые плитки), недостающие — считаем.
            enum Rendered {
                Full(std::sync::Arc<Vec<u8>>),
            }
            let mut rendered: Vec<(Key, Rendered)> = Vec::with_capacity(batch.len());
            let mut need: Vec<Key> = Vec::with_capacity(batch.len());
            for k in &batch {
                if let Some(px) = self.full_tiles.get(*k) {
                    rendered.push((*k, Rendered::Full(px)));
                } else {
                    need.push(*k);
                }
            }
            let t_batch = Instant::now();
            let mut dbg_rp = |tag: &str, extra: &str| {
                if std::env::var_os("PAINT_RP_TIME").is_some() {
                    crate::dlog::line(format!("rp {tag}: {:.3} {extra}", t_batch.elapsed().as_secs_f64() * 1000.0));
                }
            };
            if !need.is_empty() {
                let from_gpu = if use_live_gpu {
                    // Тот же GPU-шейдер, что и на мазке: возвращает базовые RGBA (при «小p»
                    // без текстуры/шашки, их наложит decode_screen_tile, как и в CPU-пути).
                    gpu_live::render_tile_batch(doc, &need, self.render_adjusts.as_deref(), canvas_on)
                        .map(|tiles| need.iter().copied().zip(tiles).collect::<Vec<_>>())
                } else if use_gpu {
                    self.gpu_race.render(doc, &need, self.render_adjusts.as_deref(), 0)
                } else {
                    None
                };
                if let Some(tiles) = from_gpu {
                    // Видеокарта всегда возвращает полноразмерную непрозрачную плитку:
                    // кладём её в кэш, чтобы другие уровни LOD считались из неё.
                    for (k, p) in tiles {
                        let px = std::sync::Arc::new(p);
                        self.full_tiles.insert(k, px.clone());
                        rendered.push((k, Rendered::Full(px)));
                    }
                } else {
                    // Пустые плитки считаются мгновенно — их дешевле сделать одной нитью, чем
                    // 12 раз заводить потоки на пачку.
                    let blank = need.iter().all(|k| dr.blank(doc, *k));
                    let done: Vec<(Key, std::sync::Arc<Vec<u8>>)> = if blank || need.len() < 2 {
                        need.iter().map(|k| (*k, std::sync::Arc::new(doc.render_tile_with(*k, &dr)))).collect()
                    } else {
                        // Общий пул потоков: собственный `thread::scope` на каждую пачку стоил
                        // заметную долю кадра (заведение десятка потоков на ОС).
                        let tiles = doc.render_tiles_with(&need, &dr);
                        need.iter().copied().zip(tiles.into_iter().map(std::sync::Arc::new)).collect()
                        // (внутри — параллельный пул; для стопки с одним слоем «линий»
                        // все поля считаются одной пачкой заданий видеокарте)
                    };
                    for (k, px) in done {
                        self.full_tiles.insert(k, px.clone());
                        rendered.push((k, Rendered::Full(px)));
                    }
                }
            }
            let gpu_ready = doc.gpu_stack().is_some_and(|(_, st, _)| {
                st.len() >= 6 || st.iter().any(|op| matches!(op, paint_core::document::GpuOp::Brightness { .. } | paint_core::document::GpuOp::Curves { .. }))
            });
            dbg_rp("render", &format!("batch={} need={} cached={} use_gpu={} live_gpu={}", batch.len(), need.len(), batch.len() - need.len(), use_gpu, use_live_gpu));
            if batch.len() >= 256 && !use_gpu && !use_live_gpu && gpu_ready && gpu_filter::current().is_some() {
                self.gpu_race.note_cpu(t_batch.elapsed().as_secs_f64() / batch.len() as f64);
            }
            if !use_gpu && !use_live_gpu && !batch.is_empty() {
                let per_tile = t_batch.elapsed().as_secs_f64() / batch.len() as f64;
                est = Some(match est {
                    Some(e) => e * 0.5 + per_tile * 0.5,
                    None => per_tile,
                });
            }
            let level_already = level;
            // Новая экранная плитка на уровне 1:1 во время штриха: сводим её сразу целиком,
            // иначе на переднем крае кисти видна прозрачная дыра. Вне штриха (открытие,
            // переключение вкладки, смена слоя, смена LOD) не префетчим: очередь уже несёт
            // нужные плитки, а последовательный обход 16 плиток на UI-потоке — это главный
            // тормоз первого кадра. Результаты текущей пачки переиспользуем, недостающие
            // куски считаем параллельно, а не по одному на потоке интерфейса.
            if level_already == 0 && self.live.is_some() {
                let mut pos: HashMap<Key, usize> = HashMap::with_capacity(rendered.len());
                for (i, (k, _)) in rendered.iter().enumerate() {
                    pos.insert(*k, i);
                }
                let span = DT << level;
                let mut seen: Vec<(i32, i32)> = Vec::new();
                let mut new_dks: Vec<(i32, i32)> = Vec::new();
                let mut missing: Vec<Key> = Vec::new();
                let mut missing_set: HashSet<Key> = HashSet::new();
                for (key, _) in rendered.iter() {
                    let dk = self.disp_key(*key);
                    if self.display.contains_key(&dk) || seen.contains(&dk) {
                        continue;
                    }
                    seen.push(dk);
                    new_dks.push(dk);
                    for sy in 0..SUB {
                        for sx in 0..SUB {
                            let k = ((dk.0 * span + sx * TILE) / TILE, (dk.1 * span + sy * TILE) / TILE);
                            if k.0 < 0 || k.1 < 0 || k.0 * TILE >= w || k.1 * TILE >= h {
                                continue;
                            }
                            if !pos.contains_key(&k) && missing_set.insert(k) {
                                missing.push(k);
                            }
                        }
                    }
                }
                let extra: HashMap<Key, Vec<u8>> = if missing.is_empty() {
                    HashMap::new()
                } else if missing.len() == 1 {
                    let k = missing[0];
                    HashMap::from([(k, doc.render_tile_with(k, &dr))])
                } else {
                    // Недостающие куски новой экранной плитки считаем одной пачкой: для
                    // слоя «линий» поля тогда уходят на видеокарту одним проходом, а не
                    // отдельным синхронным вызовом на каждую из 15 плиток.
                    let tiles = doc.render_tiles_with(&missing, &dr);
                    missing.into_iter().zip(tiles).collect()
                };
                for dk in new_dks {
                    let mut pixels = vec![Color32::TRANSPARENT; (DT * DT) as usize];
                    let mut shown = HashSet::new();
                    for sy in 0..SUB {
                        for sx in 0..SUB {
                            let k = ((dk.0 * span + sx * TILE) / TILE, (dk.1 * span + sy * TILE) / TILE);
                            if k.0 < 0 || k.1 < 0 || k.0 * TILE >= w || k.1 * TILE >= h {
                                continue;
                            }
                            let (ox, oy) = (sx * TILE, sy * TILE);
                            if let Some(&i) = pos.get(&k) {
                                match &rendered[i].1 {
                                    Rendered::Full(bytes) => {
                                        let screen = if canvas_on {
                                            std::borrow::Cow::Owned(doc.canvas_paper_display_bytes(k, bytes.as_slice()))
                                        } else {
                                            std::borrow::Cow::Borrowed(bytes.as_slice())
                                        };
                                        for y in 0..TILE {
                                            let dst = ((oy + y) * DT + ox) as usize;
                                            let src = (y * TILE) as usize * 4;
                                            for x in 0..TILE as usize {
                                                let i = src + x * 4;
                                                pixels[dst + x] = Color32::from_rgb(screen[i], screen[i + 1], screen[i + 2]);
                                            }
                                        }
                                    }
                                }
                            } else if let Some(bytes) = extra.get(&k) {
                                let screen = if canvas_on {
                                    std::borrow::Cow::Owned(doc.canvas_paper_display_bytes(k, bytes))
                                } else {
                                    std::borrow::Cow::Borrowed(bytes.as_slice())
                                };
                                for y in 0..TILE {
                                    let dst = ((oy + y) * DT + ox) as usize;
                                    let src = (y * TILE) as usize * 4;
                                    for x in 0..TILE as usize {
                                        let i = src + x * 4;
                                        pixels[dst + x] = Color32::from_rgb(screen[i], screen[i + 1], screen[i + 2]);
                                    }
                                }
                            }
                            shown.insert(k);
                        }
                    }
                    self.display.insert(dk, DisplayTile { pixels, texture: None, gpu: None, dirty: (1 << (SUB * SUB)) - 1, options: None, shown });
                }
            }
            // Раскладываем её по плиткам на рабочие потоки (результат побитово прежний),
            // а здесь только копируем готовые куски в экранные плитки. Порог небольшой:
            // даже 8 плиток с холстовой текстурой «小p» на UI-потоке стоят миллисекунды.
            let t_dec0 = Instant::now();
            let decoded: Vec<(Key, Vec<Color32>)> = if rendered.len() <= 8 || threads < 2 {
                rendered
                    .iter()
                    .map(|(k, r)| {
                        let Rendered::Full(bytes) = r;
                        (*k, decode_screen_tile(doc, *k, bytes.as_slice(), level))
                    })
                    .collect()
            } else {
                paint_core::par::collect(rendered.len(), |i| {
                    let (k, r) = &rendered[i];
                    let Rendered::Full(bytes) = r;
                    (*k, decode_screen_tile(doc, *k, bytes.as_slice(), level))
                })
            };
            let dec_ms = t_dec0.elapsed().as_secs_f64() * 1000.0;
            dbg_rp("decode", &format!("n={} par={dec_ms:.2}", decoded.len()));
            let t_cp0 = Instant::now();
            let mut new_tiles = 0usize;
            for (key, block) in decoded {
                let dkey = self.disp_key(key);
                self.disp_evicted.remove(&dkey);
                // Уменьшенный уровень: новая плитка показывается только целиком (её куски
                // сводятся по ходу) — до готовности держим прежний кадр, но недолго.
                if level > 0 && !self.display.contains_key(&dkey) {
                    self.hold = Some(self.hold.unwrap_or_else(Instant::now));
                }
                if !self.display.contains_key(&dkey) {
                    new_tiles += 1;
                }
                let tile = self.display.entry(dkey).or_insert_with(|| DisplayTile {
                    pixels: vec![Color32::TRANSPARENT; (DT * DT) as usize],
                    texture: None,
                    gpu: None,
                    dirty: 0,
                    options: None,
                    shown: HashSet::new(),
                });
                // плитка холста ложится в экранную уменьшенной в 2^level раз (средним квадрата)
                let span = DT << level;
                let (ox, oy) = ((key.0 * TILE - dkey.0 * span) >> level, (key.1 * TILE - dkey.1 * span) >> level);
                let cs = if level == 0 { TILE as usize } else { (TILE >> level) as usize };
                for y in 0..cs {
                    let dst = ((oy + y as i32) * DT + ox) as usize;
                    tile.pixels[dst..dst + cs].copy_from_slice(&block[y * cs..y * cs + cs]);
                }
                tile.dirty |= 1 << ((oy / TILE) * SUB + ox / TILE);
                tile.shown.insert(key);
                self.nav_dirty.insert(key);
            }
            dbg_rp("copy", &format!("loop={:.2} new={new_tiles} disp={}", t_cp0.elapsed().as_secs_f64() * 1000.0, self.display.len()));
            if started.elapsed() > budget {
                break;
            }
        }
        if std::env::var_os("PAINT_RP_TIME").is_some() {
            crate::dlog::line(format!("rp total: {:.2} batches={} tiles={}", started.elapsed().as_secs_f64() * 1000.0, dbg_batches, dbg_tiles));
        }
        if prof_on {
            eprintln!("tileprof: {}", paint_core::document::prof::dump(false));
        }
        // Видимое готово — в простое догружаем остальной холст в кэш, чтобы быстрое
        // уменьшение масштаба не открывало пустые области за пределами прежнего окна.
        if allow_idle && self.queue.is_empty() && self.live.is_none() && self.hold.is_none() {
            let now = Instant::now();
            let limit = (started + budget).min(now + Duration::from_millis(8));
            let pointer_down = self.ctx.as_ref().is_some_and(|c| c.input(|i| i.pointer.any_down()));
            let busy = self.view_busy_until.is_some_and(|t| now < t);
            if busy || pointer_down || now >= limit {
                // Идёт масштабирование/панорама или ввод: фон не трогаем в этом кадре.
                // Флаг оставляем, чтобы после паузы ввода работа гарантированно продолжилась.
                self.prefetch_more = true;
            } else {
                let mut more = if self.prefetch_full_tiles(limit, threads) {
                    true
                } else {
                    let (tw, th) = ((self.doc.width as i32 + TILE - 1) / TILE, (self.doc.height as i32 + TILE - 1) / TILE);
                    let covered = tw > 0 && th > 0 && (tw as usize) * (th as usize) <= FULL_CACHE_TILES;
                    covered && self.pyramid_step(limit, threads)
                };
                // Текстуры готовых плиток пирамиды загружаем заранее, по 4 за кадр:
                // смена масштаба потом не делает десятки загрузок в одном кадре.
                // Вызываем всегда: если бюджет кадра исчерпан, шаг сам вернёт «есть ещё»,
                // и предзагрузка продолжится в следующем кадре.
                more |= self.preupload_step(limit, 4);
                self.prefetch_more = more;
            }
        }
    }

    fn zoomed_out_texture_options() -> egui::TextureOptions {
        if std::env::var_os("PAINT_NO_MIPMAP").is_some() {
            egui::TextureOptions::LINEAR
        } else {
            egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR }
        }
    }

    fn texture_options_for_level(&self, level: u32) -> egui::TextureOptions {
        if level == 0 {
            self.tex_options
        } else {
            Self::zoomed_out_texture_options()
        }
    }

    /// Выбор фильтрации текстуры плиток с гистерезисом у порогов 100 %, 99 % и 200 %.
    fn update_tex_mode(&mut self, shown: f32, vang: f32) -> egui::TextureOptions {
        let no_mip = std::env::var_os("PAINT_NO_MIPMAP").is_some();
        let exact100 = (shown - 1.0).abs() < 1e-4 && vang == 0.0;
        let mode = self.tex_mode;
        let next = if shown >= 2.05 || (mode == 2 && shown > 1.95) {
            2
        } else if exact100 || (mode == 3 && shown > 0.995 && shown < 1.005) {
            3
        } else if !no_mip && (shown < 0.97 || (mode == 1 && shown < 1.03)) {
            1
        } else {
            0
        };
        self.tex_mode = next;
        let opts = match next {
            2 | 3 => egui::TextureOptions::NEAREST,
            1 => Self::zoomed_out_texture_options(),
            _ => egui::TextureOptions::LINEAR,
        };
        self.tex_options = opts;
        opts
    }

    /// Заранее поднимает в текстуры готовые экранные плитки (пирамида, затем активный
    /// уровень): в простое это растянуто по кадрам, а переключение масштаба и панорама
    /// не делают десятки загрузок в одном кадре.
    fn preupload_step(&mut self, deadline: Instant, max_uploads: usize) -> bool {
        let Some(ctx) = self.ctx.clone() else { return false };
        let (ww, hh) = (self.doc.width as i32, self.doc.height as i32);
        if ww <= 0 || hh <= 0 {
            return false;
        }
        let mut cand: Vec<(bool, u32, (i32, i32))> = Vec::with_capacity(max_uploads + 1);
        // Сначала самые грубые уровни: их плиток мало, а при уменьшении они нужны первыми.
        let mut levels: Vec<u32> = self.level_maps.keys().copied().collect();
        levels.sort_unstable_by(|a, b| b.cmp(a));
        'outer: for lv in levels {
            if let Some(map) = self.level_maps.get(&lv) {
                for (&dk, t) in map {
                    if t.texture.is_none() && Self::tile_ready(t, dk, lv, ww, hh) {
                        cand.push((false, lv, dk));
                        if cand.len() > max_uploads {
                            break 'outer;
                        }
                    }
                }
            }
        }
        if cand.len() <= max_uploads {
            let lv = self.disp_level;
            for (&dk, t) in &self.display {
                if t.texture.is_none() && Self::tile_ready(t, dk, lv, ww, hh) {
                    cand.push((true, lv, dk));
                    if cand.len() > max_uploads {
                        break;
                    }
                }
            }
        }
        if cand.is_empty() {
            return false;
        }
        let mut uploaded = 0usize;
        for (active, lv, dk) in cand.iter().copied() {
            if uploaded >= max_uploads || Instant::now() >= deadline {
                break;
            }
            let opts = self.texture_options_for_level(lv);
            if active {
                if let Some(t) = self.display.get_mut(&dk) {
                    if t.texture.is_none() {
                        let img = egui::ColorImage { size: [DT as usize, DT as usize], pixels: t.pixels.clone() };
                        t.texture = Some(ctx.load_texture(format!("tile-l{lv}-{}-{}", dk.0, dk.1), img, opts));
                        t.dirty = 0;
                        t.options = Some(opts);
                        uploaded += 1;
                    }
                }
            } else if let Some(t) = self.level_maps.get_mut(&lv).and_then(|m| m.get_mut(&dk)) {
                if t.texture.is_none() {
                    let img = egui::ColorImage { size: [DT as usize, DT as usize], pixels: t.pixels.clone() };
                    t.texture = Some(ctx.load_texture(format!("tile-l{lv}-{}-{}", dk.0, dk.1), img, opts));
                    t.dirty = 0;
                    t.options = Some(opts);
                    uploaded += 1;
                }
            }
        }
        uploaded < cand.len()
    }

    
    /// Экранная плитка на уменьшенном уровне готова только когда в неё легли все
    /// полноразмерные плитки холста, попадающие в её область (края холста учитываются).
    fn tile_ready(t: &DisplayTile, dk: (i32, i32), level: u32, w: i32, h: i32) -> bool {
        let per = SUB << level;
        // Обрезаем обход по реальной сетке холста: на крупных LOD per доходит до 256
        // (65536 проверок на плитку), хотя вне холста ключей всё равно нет.
        let nx_tiles = (w + TILE - 1) / TILE;
        let ny_tiles = (h + TILE - 1) / TILE;
        let bx = (dk.0 * per).max(0);
        let by = (dk.1 * per).max(0);
        let ex = ((dk.0 + 1) * per).min(nx_tiles);
        let ey = ((dk.1 + 1) * per).min(ny_tiles);
        if bx == 0 && by == 0 && ex <= 0 && ey <= 0 {
            return true;
        }
        let needed = ((ex - bx).max(0) as usize) * ((ey - by).max(0) as usize);
        if t.shown.len() < needed {
            return false;
        }
        for ky in by..ey {
            for kx in bx..ex {
                if !t.shown.contains(&(kx, ky)) {
                    return false;
                }
            }
        }
        true
    }

    fn disp_tile_ready(&self, dk: (i32, i32), level: u32) -> bool {
        let (ww, hh) = (self.doc.width as i32, self.doc.height as i32);
        // Плитка вне холста не нужна: её нет в `display`, но вид в неё попадает,
        // когда холст целиком на экране (рамка/поля вокруг). Раньше из-за этого
        // `view_disp_ready()` навсегда оставался false и GPU-показ не включался.
        if !Self::tile_has_doc(dk, level, ww, hh) {
            return true;
        }
        let Some(t) = self.display.get(&dk) else { return false };
        Self::tile_ready(t, dk, level, ww, hh) && (t.texture.is_some() || t.gpu.is_some())
    }

    /// Попадает ли плитка `dk` уровня `level` в сетку холста (есть ли в ней хотя бы одна
    /// плитка документа).
    fn tile_has_doc(dk: (i32, i32), level: u32, w: i32, h: i32) -> bool {
        let per = (SUB << level).max(1);
        let nx = (w + TILE - 1) / TILE;
        let ny = (h + TILE - 1) / TILE;
        let bx = (dk.0 * per).max(0);
        let by = (dk.1 * per).max(0);
        let ex = ((dk.0 + 1) * per).min(nx);
        let ey = ((dk.1 + 1) * per).min(ny);
        bx < ex && by < ey
    }

    /// Все экранные плитки, пересекающие окно, готовы (для снятия подложки прежнего вида).
    fn view_disp_ready(&self) -> bool {
        let Some([x0, y0, x1, y1]) = self.view_tiles else { return true };
        let per = (SUB << self.disp_level).max(1);
        for dy in y0.div_euclid(per)..=y1.div_euclid(per) {
            for dx in x0.div_euclid(per)..=x1.div_euclid(per) {
                if !self.disp_tile_ready((dx, dy), self.disp_level) {
                    return false;
                }
            }
        }
        true
    }

    /// Экранная плитка текущего уровня, в которую ложится плитка холста `key`.
    fn disp_key(&self, key: Key) -> (i32, i32) {
        let span = DT << self.disp_level;
        ((key.0 * TILE).div_euclid(span), (key.1 * TILE).div_euclid(span))
    }

    /// Плитка холста — в виде или рядом (в пределах экранной плитки вокруг); без сведений о виде —
    /// всё «рядом».
    fn near_view(&self, key: Key) -> bool {
        let m = SUB << self.disp_level;
        self.view_tiles.is_none_or(|[x0, y0, x1, y1]| key.0 >= x0 - m && key.0 <= x1 + m && key.1 >= y0 - m && key.1 <= y1 + m)
    }

    /// Уровень детализации для показанного масштаба `shown` (1 — пиксель холста на пиксель
    /// экрана): 0 — от 50 %, дальше по уровню на каждое уменьшение вдвое, до 64 раз. Запас в
    /// 15 % у границ — чтобы уровень не скакал туда-сюда.
    fn pick_level(&mut self, shown: f32) -> bool {
        let l = (1.0 / shown.max(1e-6)).log2();
        let up = ((l - 0.15).floor().max(0.0) as u32).min(6);
        let down = ((l + 0.15).floor().max(0.0) as u32).min(6);
        let next = if self.disp_level < up { up } else if self.disp_level > down { down } else { return false };
        // Прежний уровень кладём в пирамиду (не теряем уже загруженные текстуры),
        // целевой уровень берём из пирамиды, если он уже собран.
        let old_level = self.disp_level;
        let old = std::mem::take(&mut self.display);
        if !old.is_empty() {
            self.level_maps.insert(old_level, old);
        }
        self.disp_level = next;
        self.disp_evicted.clear();
        // Очередь прежнего уровня больше не нужна: её ключи считались под другой LOD.
        // Оставленные хвосты ставились впереди новых и тормозили первый кадр после смены.
        self.queue.clear();
        self.queued.clear();
        self.filled_view = None;
        if let Some(m) = self.level_maps.remove(&next) {
            self.display = m;
        } else {
            self.display = DisplayMap::new();
        }
        // Подложка должна ссылаться на карту, которая реально лежит в level_maps:
        // целевой уровень только что изъят в display, а прежний — только что положен.
        if self.disp_fallback.is_some_and(|fl| fl == next || !self.level_maps.contains_key(&fl)) {
            self.disp_fallback = None;
        }
        if self.disp_fallback.is_none() && self.level_maps.contains_key(&old_level) {
            self.disp_fallback = Some(old_level);
        }
        true
    }

    fn can_paint(&self) -> bool {
        self.doc
            .layer(&self.selected)
            .is_some_and(|l| l.children.is_none() && l.visible && l.paintable())
    }

    /// Текущий нажим и признак «ластик на обратном конце пера».
    fn pressure(&mut self) -> (f32, bool) {
        let (fresh, pose, api) = self.pen.lock().ok().map_or((None, [0.0; 3], ""), |s| {
            let fresh = s.at.filter(|t| t.elapsed() < Duration::from_millis(250)).map(|_| (s.pressure, s.eraser));
            (fresh, [s.tilt, s.tilt_heading, s.rotation], s.api)
        });
        // наклон и поворот пера — для динамики кисти
        if let Some(live) = self.live.as_mut() {
            live.stroke.pen = if fresh.is_some() { pose } else { [0.0; 3] };
        }
        let m = self.opts.min_pressure;
        let gate = |p: f32| ((p - m) / (1.0 - m)).max(0.0);
        let (raw, pressure, eraser, source) = match (fresh, self.touch_force) {
            (Some((p, e)), _) => (p, gate(self.opts.pressure_curve.apply(p)), e, if api == "WinTab" { tr("перо (WinTab)") } else if api == "AppKit" { "AppKit" } else { tr("перо (XInput 2)") }),
            (None, Some(f)) if self.touch_down || (self.stroke_by_touch && (self.live.is_some() || self.line_stroke.is_some() || self.sel_stroke.is_some() || self.mask_stroke.is_some())) => (f, gate(self.opts.pressure_curve.apply(f)), false, tr("перо (Windows Ink)")),
            _ => (1.0, 1.0, false, tr("мышь")),
        };
        // нажим слабее порога — перо будто не касается (мышь не в счёт)
        self.below_min = m > 0.0 && self.opts.pressure_curve.apply(raw) < m;
        self.last_pressure = pressure;
        self.last_source = source;
        let e = self.pen_stats.entry(source).or_insert((f32::MAX, f32::MIN, 0));
        *e = (e.0.min(pressure), e.1.max(pressure), e.2 + 1);
        (pressure, eraser)
    }

    /// Точка штриха на линейке, если линейка показана и не отключена.
    /// `first` — начало штриха (перспектива выбирает направление по первому движению).
    fn snap_to_ruler(&mut self, p: InputPoint, first: bool) -> InputPoint {
        if !self.ruler.active() {
            return p;
        }
        let [x, y] = if matches!(self.ruler.kind, ruler::Kind::Perspective(_)) {
            self.ruler.snap_perspective([p.x, p.y], first, self.zoom)
        } else if self.ruler.starts_from_stroke() {
            self.ruler.snap_from([p.x, p.y], first)
        } else {
            self.ruler.snap([p.x, p.y])
        };
        InputPoint { x, y, ..p }
    }

    /// Показать или спрятать линейку; при первом показе на холсте — поставить посреди вида.
    fn toggle_ruler(&mut self) {
        self.ruler.visible = !self.ruler.visible;
        if self.ruler.visible && !self.ruler.placed {
            self.reset_ruler();
        }
    }

    /// Середина вида и его меньшая сторона в точках холста.
    fn view_frame(&self) -> ([f32; 2], f32) {
        let xf = ViewXf::new(self.view, self.zoom, self.offset, self.view_angle, self.view_flip);
        let c = xf.to_canvas(self.view.center());
        ([c.x, c.y], self.view.width().min(self.view.height()).max(100.0) / self.zoom)
    }

    /// Показать линейку перспективы с `n` точками схода (точки — посреди вида, если их число
    /// сменилось или линейка ещё не ставилась).
    fn show_perspective(&mut self, n: u8) {
        let kind = ruler::Kind::Perspective(n);
        let changed = self.ruler.kind != kind;
        self.ruler.kind = kind;
        if !self.ruler.placed {
            self.reset_ruler();
        } else if changed {
            let (c, min) = self.view_frame();
            self.ruler.place_vps(c, min);
        }
        self.ruler.visible = true;
    }

    fn reset_ruler(&mut self) {
        let (c, min) = self.view_frame();
        self.ruler.reset(c, min);
    }

    fn begin_stroke(&mut self, p: InputPoint, eraser_end: bool) {
        // точки прошлого штриха (если его сбросили без `end_stroke`) — не в этот
        self.pending_points.clear();
        self.stroke_by_touch = self.touch_down;
        let shap = self.doc.layer(&self.selected).is_some_and(|l| {
            l.visible && !l.lock_paint && !l.lock_all && l.vector.as_ref().is_some_and(|v| &v.kind == b"shap")
        });
        if shap && self.filter.is_none() && self.shape_tool == ShapeTool::Curve {
            self.plot_point(p);
            return;
        }
        if shap && self.filter.is_none() && matches!(self.shape_tool, ShapeTool::Color | ShapeTool::Edit) {
            self.begin_shape_edit(p);
            return;
        }
        if shap && self.filter.is_none() {
            // слой фигур: протяжка задаёт рамку фигуры
            self.shape_drag = Some((Vec2::new(p.x, p.y), Vec2::new(p.x, p.y)));
            return;
        }
        let liwk = self.doc.layer(&self.selected).is_some_and(|l| {
            l.visible && !l.lock_paint && !l.lock_all && l.vector.as_ref().is_some_and(|v| &v.kind == b"liwk")
        });
        let tool = if eraser_end { LineTool::Eraser } else { self.line_tool };
        if liwk && matches!(tool, LineTool::Line | LineTool::Curve) && self.filter.is_none() {
            let p = self.snap_to_ruler(p, true);
            self.plot_point(p);
            return;
        }
        if liwk && tool != LineTool::Pen && self.filter.is_none() {
            let layer = self.doc.layer(&self.selected).unwrap();
            let raw = &layer.vector.as_ref().unwrap().raw;
            match paint_formats::sai2_vector::parse(raw, true) {
                Ok(shapes) => {
                    let reach = 6.0 / self.zoom as f64;
                    let node = matches!(tool, LineTool::Edit | LineTool::Pressure)
                        .then(|| paint_formats::linework::hit_node(&shapes, p.x as f64, p.y as f64, reach))
                        .flatten();
                    let start_weight = node
                        .and_then(|(si, pi, ni)| shapes.get(si)?.paths.get(pi)?.points.get(ni).map(|c| c.weight))
                        .unwrap_or(1.0);
                    let raw_now = raw_hash(raw);
                    let group = match (&self.cp_sel, node) {
                        (Some(sel), Some(n)) if sel.path == self.selected && sel.raw == raw_now && sel.nodes.contains(&n) && tool == LineTool::Edit => {
                            sel.nodes.iter().filter_map(|&k| Some((k, node_pos(&shapes, k)?))).collect()
                        }
                        _ => Vec::new(),
                    };
                    self.line_edit = Some(LineEdit {
                        path: self.selected.clone(),
                        shapes,
                        orig_pixels: layer.pixels.clone(),
                        node,
                        start_y: p.y,
                        start_weight,
                        changed: false,
                        start: [p.x as f64, p.y as f64],
                        moved: false,
                        group,
                        stale: false,
                    });
                    self.line_apply(tool, p);
                }
                Err(e) => self.status = trf("Кривые слоя не прочитаны: {0}", &[&e]),
            }
            return;
        }
        let p = self.snap_to_ruler(p, true);
        if liwk && !eraser_end && !self.sel_tool() && self.filter.is_none() {
            // перо слоя контура: точки копятся, по отрыву становятся кривой
            self.smoother = Stabilizer::with_level(self.stabilizer);
            let q = self.smoother.push(p);
            self.line_stroke = Some(vec![paint_core::vectorize::StrokePoint { at: [q.x as f64, q.y as f64], pressure: q.pressure as f64 }]);
            return;
        }
        if self.filter.is_some() {
            self.status = String::from(tr("Сначала закройте окно фильтра (OK или «Отмена»)"));
            return;
        }
        if !self.mask_edit && !self.sel_tool() && self.doc.timeline.enabled && self.selected.len() > 1 {
            // cel папки анимации рисуется, только когда он показан в текущем кадре
            let (last, parent) = self.selected.split_last().unwrap();
            if let Some(track) = self.doc.layer(parent).and_then(|p| p.anim.as_deref()) {
                let shown = track.cel_at(self.doc.timeline.frame);
                let name = self.doc.layer(parent).and_then(|p| p.children.as_ref()?.get(*last)).map(|c| c.name.as_str());
                if shown.is_none() || shown != name {
                    self.status = String::from(tr("Этот cel не показан в текущем кадре: выберите кадр, где он стоит, или поставьте его сюда (правый щелчок в «Таймлайне»)"));
                    return;
                }
            }
        }
        if !self.mask_edit && !self.sel_tool() && self.doc.layer(&self.selected).is_some_and(|l| l.puppet.is_some()) {
            self.status = String::from(tr("Слой-марионетка: рисунок меняется булавками; чтобы рисовать, снимите марионетку («Слой → Марионетка (Puppet)…»)"));
            return;
        }
        if !self.mask_edit && !self.sel_tool() && self.doc.layer(&self.selected).is_some_and(|l| l.adjust.is_some()) {
            self.status = String::from(tr("Слой коррекции: рисовать можно только в его маске"));
            return;
        }
        if self.mask_edit && !self.sel_tool() {
            // кисть рисует в маске: тёмный цвет скрывает слой, светлый и ластик — показывают
            let Some(orig) = self.doc.layer(&self.selected).and_then(|l| l.mask.clone()) else {
                self.mask_edit = false;
                self.status = String::from(tr("У слоя нет маски"));
                return;
            };
            let mut params = if eraser_end { self.brushes[self.eraser_index()].params } else { self.brushes[self.brush].params };
            params.mix = None;
            let erase = eraser_end || matches!(self.kind(), ToolKind::Eraser | ToolKind::BinEraser);
            let c = self.color();
            let lum = (c.r() as u32 * 77 + c.g() as u32 * 150 + c.b() as u32 * 29) >> 8;
            let target = if erase { 0 } else { ((255 - lum.min(255)) * 0x4000 / 255) as u16 };
            self.smoother = Stabilizer::with_level(self.stabilizer);
            self.stroke_by_touch = self.touch_down;
            let mut st = Stroke::new(params);
            st.mirror = self.mirror();
            st.set_grain(self.grain_for(if eraser_end { self.eraser_index() } else { self.brush }));
            let tool_index = if eraser_end { self.eraser_index() } else { self.brush };
            self.attach_dynamics(&mut st, tool_index);
            st.add_point(self.smoother.push(p));
            let keys = self.doc.mask_stroke_preview(&self.selected.clone(), &orig.hide, &st.mask, target);
            self.invalidate(keys);
            self.mask_stroke = Some((st, orig, target));
            return;
        }
        if !eraser_end && self.sel_tool() {
            // перо и ластик выделения рисуют не в слой, а в выделение
            self.smoother = Stabilizer::with_level(self.stabilizer);
            let mut s = Stroke::new(self.brushes[self.brush].params);
            s.mirror = self.mirror();
            let q = self.smoother.push(p);
            s.add_point(q);
            self.sel_stroke = Some((s, vec![Vec2::new(q.x, q.y)]));
            return;
        }
        if !self.can_paint() {
            let kind = self.doc.layer(&self.selected).and_then(|l| l.vector.as_ref().map(|v| v.kind));
            self.status = if self.doc.layer(&self.selected).is_some_and(|l| l.scene3d.is_some()) {
                String::from(tr("Это слой 3D: рисуйте на слое выше (в окне «3D» мышь — «рисование»); «Слой → Растеризовать слой» — сделать обычным"))
            } else if kind == Some(*b"text") {
                String::from(tr("Это текстовый слой: кистью он не правится (как в SAI). «Слой → Растеризовать слой» — сделать обычным"))
            } else if kind == Some(*b"pers") || kind == Some(*b"grid") {
                String::from(tr("Это линейка перспективы из более новой SAI: она сохранится в файле как была"))
            } else if kind.is_some() {
                String::from(tr("Это слой контура или фигур: кистью он не правится (как в SAI). «Слой → Растеризовать слой» — сделать обычным"))
            } else {
                String::from(tr("Рисовать можно на видимом обычном слое без запрета рисования — выберите его в списке справа"))
            };
            return;
        }
        let mut params = if eraser_end {
            self.brushes[self.eraser_index()].params
        } else {
            self.brushes[self.brush].params
        };
        // «прозрачный цвет», как в SAI: кисть стирает своей формой
        if self.transparent && !eraser_end {
            params.erase = true;
            params.mix = None;
        }
        self.stroke_by_touch = self.touch_down;
        self.smoother = Stabilizer::with_level(self.stabilizer);
        let c = self.color();
        if !params.erase {
            self.push_recent(c);
        }
        let mut stroke = Stroke::new(params);
        stroke.mirror = self.mirror();
        stroke.set_grain(self.grain_for(if eraser_end { self.eraser_index() } else { self.brush }));
        let tool_index = if eraser_end { self.eraser_index() } else { self.brush };
        self.attach_dynamics(&mut stroke, tool_index);
        // прямая, как в SAI: кнопка «Прямая линия» — весь штрих прямой от точки нажатия;
        // Shift + нажатие — прямая от конца прошлого штриха
        let shift = self.ctx.as_ref().is_some_and(|c| c.input(|i| i.modifiers.shift));
        self.line_from = match self.last_end {
            Some(e) if shift => Some((e, eraser_end)),
            _ if self.straight => Some((p, eraser_end)),
            _ => None,
        };
        self.last_point = Some(p);
        let rgb = self.stroke_color(&mut stroke);
        stroke.set_bounds(self.doc.width as i32, self.doc.height as i32);
        if self.line_from.is_some() {
            self.live = Some(LiveStroke::new(self.selected.clone(), stroke, rgb));
            self.straight_to(p);
            return;
        }
        gpu_live::chroma_cache_clear();
        let mut live = LiveStroke::new(self.selected.clone(), stroke, rgb);
        self.live_preview_set(&live);
        let q = self.smoother.push(p);
        self.shift_lock = None;
        let anti = self.brushes[tool_index].anti_hook;
        if anti > 0.0 {
            self.hook = Some(HookBuf { range: anti / self.zoom, start_done: false, buf: vec![q], done: Vec::new() });
        } else {
            self.hook = None;
            live.stroke.add_point(q);
        }
        let mut keys = self.doc.live_update(&mut live);
        if live.stroke.is_mixing() && !live.stroke.mixed_live_active() {
            keys.extend(self.doc.flush_live_vram(&mut live));
        }
        self.gpu_live_note(&live, &keys);
        self.live = Some(live);
        self.invalidate(keys);
    }

    /// Прямой штрих: убрать прежний вид и провести заново от начала до `p` (нажим — плавно от
    /// нажима в начале к текущему).
    fn straight_to(&mut self, p: InputPoint) {
        let (Some((a, eraser)), Some(old)) = (self.line_from, self.live.take()) else { return };
        let old_uid = self.doc.layer(&old.path).map(|l| l.uid);
        let mut preview_keys: Vec<Key> = self.gpu_live_preview_keys.drain().collect();
        preview_keys.sort_unstable();
        let keys = self.doc.live_cancel(old);
        if self.gpu_live_active {
            if let Some(uid) = old_uid {
                self.gpu_live_note_layer(uid, &keys);
                if !preview_keys.is_empty() {
                    self.gpu_live_note_layer(uid, &preview_keys);
                }
            }
        }
        self.invalidate(keys);
        let mut params = self.brushes[if eraser { self.eraser_index() } else { self.brush }].params;
        if self.transparent && !eraser {
            params.erase = true;
            params.mix = None;
        }
        let mut stroke = Stroke::new(params);
        stroke.set_grain(self.grain_for(if eraser { self.eraser_index() } else { self.brush }));
        let tool_index = if eraser { self.eraser_index() } else { self.brush };
        self.attach_dynamics(&mut stroke, tool_index);
        let rgb = self.stroke_color(&mut stroke);
        stroke.set_bounds(self.doc.width as i32, self.doc.height as i32);
        gpu_live::chroma_cache_clear();
        let mut live = LiveStroke::new(self.selected.clone(), stroke, rgb);
        self.live_preview_set(&live);
        live.stroke.add_point(a);
        if (p.x - a.x).hypot(p.y - a.y) > 0.01 {
            live.stroke.add_point(p);
        }
        let mut keys = self.doc.live_update(&mut live);
        if live.stroke.is_mixing() && !live.stroke.mixed_live_active() {
            keys.extend(self.doc.flush_live_vram(&mut live));
        }
        self.gpu_live_note(&live, &keys);
        self.live = Some(live);
        self.invalidate(keys);
    }

    fn continue_stroke(&mut self, p: InputPoint) {
        if let Some((n, shapes)) = self.shape_node.as_mut() {
            paint_formats::linework::move_node(shapes, *n, p.x as f64, p.y as f64);
            self.shape_moved = true;
            return;
        }
        if let Some((_, b)) = self.shape_drag.as_mut() {
            *b = Vec2::new(p.x, p.y);
            return;
        }
        if self.line_edit.is_some() {
            let tool = if self.pen.lock().is_ok_and(|s| s.eraser) { LineTool::Eraser } else { self.line_tool };
            self.line_apply(tool, p);
            return;
        }
        let p = self.snap_to_ruler(p, false);
        if let Some(pts) = self.line_stroke.as_mut() {
            let q = self.smoother.push(p);
            pts.push(paint_core::vectorize::StrokePoint { at: [q.x as f64, q.y as f64], pressure: q.pressure as f64 });
            return;
        }
        if let Some((s, path)) = self.sel_stroke.as_mut() {
            let q = self.smoother.push(p);
            s.add_point(q);
            path.push(Vec2::new(q.x, q.y));
            return;
        }
        if let Some((st, orig, target)) = self.mask_stroke.as_mut() {
            st.add_point(self.smoother.push(p));
            let path = self.selected.clone();
            let keys = self.doc.mask_stroke_preview(&path, &orig.hide, &st.mask, *target);
            self.invalidate(keys);
            return;
        }
        if self.live.is_some() {
            self.last_point = Some(p);
        }
        if self.line_from.is_some() {
            self.straight_to(p);
            return;
        }
        if self.live.is_none() {
            return;
        }
        // Shift после начала мазка (SAI 2026): дальше — прямо по горизонтали или вертикали
        let shift = self.ctx.as_ref().is_some_and(|c| c.input(|i| i.modifiers.shift));
        let p = if shift {
            let (a, axis) = self.shift_lock.get_or_insert((p, None));
            let (dx, dy) = (p.x - a.x, p.y - a.y);
            if axis.is_none() && dx.hypot(dy) > 4.0 / self.zoom {
                *axis = Some(dx.abs() >= dy.abs());
            }
            match *axis {
                Some(true) => InputPoint { y: a.y, ..p },
                Some(false) => InputPoint { x: a.x, ..p },
                None => *a,
            }
        } else {
            self.shift_lock = None;
            p
        };
        // точка — в очередь: рисуется в `drain_points` столько, сколько успевается за кадр
        let q = self.smoother.push(p);
        self.hook_feed(q);
    }

    /// Точка мазка — в очередь рисования, а при «Срезать крючки» — сначала в придержку.
    fn hook_feed(&mut self, q: InputPoint) {
        let Some(h) = self.hook.as_mut() else {
            self.pending_points.push_back(q);
            return;
        };
        h.buf.push(q);
        if !h.start_done {
            if path_len(&h.buf) < 3.0 * h.range {
                return;
            }
            // крючок в начале — тот же поиск с другого конца
            let rev: Vec<[f32; 2]> = h.buf.iter().rev().map(|p| [p.x, p.y]).collect();
            let k = paint_brush::hook_len(&rev, h.range);
            h.buf.drain(..k);
            h.start_done = true;
        }
        while h.buf.len() > 2 && path_len(&h.buf[1..]) > h.range {
            let q = h.buf.remove(0);
            h.done.push(q);
            self.pending_points.push_back(q);
        }
        while h.done.len() > 2 && path_len(&h.done[1..]) > 2.5 * h.range {
            h.done.remove(0);
        }
    }

    /// Перо поднято: срезать крючки на концах и отдать придержанные точки.
    fn hook_flush(&mut self) {
        let Some(mut h) = self.hook.take() else { return };
        h.buf.extend(self.smoother.finish());
        let pts: Vec<[f32; 2]> = h.buf.iter().map(|p| [p.x, p.y]).collect();
        if !h.start_done {
            let rev: Vec<[f32; 2]> = pts.iter().rev().copied().collect();
            let k = paint_brush::hook_len(&rev, h.range).min(h.buf.len().saturating_sub(1));
            h.buf.drain(..k);
        }
        // крючок в конце: ищется по придержанным точкам вместе с уже отданными перед ними
        let pts: Vec<[f32; 2]> = h.done.iter().chain(h.buf.iter()).map(|p| [p.x, p.y]).collect();
        let k = paint_brush::hook_len(&pts, h.range).min(h.buf.len().saturating_sub(1));
        h.buf.truncate(h.buf.len() - k);
        self.pending_points.extend(h.buf);
    }

    /// Нарисовать точки из очереди штриха; `budget` — не дольше (окно не замирает на огромных
    /// кистях: штрих догоняет перо за несколько кадров, как в SAI), `None` — все.
    fn drain_points(&mut self, budget: Option<Duration>) {
        if self.pending_points.is_empty() {
            return;
        }
        let Some(mut live) = self.live.take() else {
            self.pending_points.clear();
            return;
        };
        self.live_preview_set(&live);
        let started = Instant::now();
        // смешивающей кисти — после каждой точки, как прежде (маска жёсткости зависит от того,
        // сколько отпечатков уже известно); обычной — крупной пачкой на кадр: раньше резали по
        // 8 точек и каждый кусок заново считал покрытие, превью и GPU-залп. На толстой кисти
        // это давало несколько синхронных залпов и пересборок одних и тех же плиток за кадр.
        let per = if live.stroke.is_mixing() { 1 } else { 256 };
        let mut keys = Vec::new();
        while !self.pending_points.is_empty() {
            let t0 = Instant::now();
            let mut n = 0;
            let mut batch = Vec::with_capacity(per);
            while n < per {
                let Some(p) = self.pending_points.pop_front() else { break };
                batch.push(p);
                n += 1;
            }
            if !batch.is_empty() {
                live.stroke.add_points(&batch);
            }
            let t = Instant::now();
            let batch_keys = self.doc.live_update(&mut live);
            self.gpu_live_note(&live, &batch_keys);
            keys.extend(batch_keys);
            if let Some(s) = &self.frame_stats {
                let mut s = s.borrow_mut();
                s.add += (t - t0).as_secs_f32() * 1000.0;
                s.cur_paint += t.elapsed().as_secs_f32() * 1000.0;
                s.moves += n;
            }
            if budget.is_some_and(|b| started.elapsed() > b) {
                break;
            }
        }
        // Влажный край уже посчитан в самой пачке (`Stroke::paint_mixed`, ветвь Preview):
        // одна и та же плитка не должна пересобираться второй раз отдельным проходом —
        // от этого край отставал на кадр и ложился поверх уже подкрашенной плитки.
        if live.stroke.is_mixing() && !live.stroke.mixed_live_active() {
            let extra = self.doc.flush_live_vram(&mut live);
            if !extra.is_empty() {
                // Эти плитки пришли из видеопамяти уже после live_update: их нельзя терять,
                // иначе в атласе останется старая версия плитки (дырки 64×64 в кадре).
                self.gpu_live_note(&live, &extra);
            }
            keys.extend(extra);
        }
        self.live = Some(live);
        self.invalidate(keys);
        if !self.pending_points.is_empty() {
            if let Some(ctx) = &self.ctx {
                ctx.request_repaint();
            }
        }
    }


    /// Сверка шейдера влажного края с процессорным проходом на неподвижных плитках:
    /// `PAINT_WET_CHECK=файл.txt` — отчёт (максимальная разница по каналам, 0…32768).
    fn wet_check(&mut self, path: &str) {
        use paint_core::pixel::from_rgba8;
        let Some(g) = gpu_wet::current() else { return };
        let wet = paint_core::wetedge::WetEdge { on: true, width: 1.2, strength: 1.0, softness: 0.3, darken: 0.4, saturation: 0.2, solid: false };
        let r = wet.edge_distance();
        let make = |seed: i32| {
            let mut pig = paint_core::tile::Tile::filled([0u16; 4]);
            let mut base = paint_core::tile::Tile::filled([0u16; 4]);
            let mut cov = paint_core::tile::Tile::filled(0u16);
            for i in 0..paint_core::tile::TILE_LEN {
                let x = (i % 64) as i32;
                let y = (i / 64) as i32;
                let a = ((x * 5 + y * 3 + seed * 17) % 200 + 40) as u8;
                pig.0[i] = from_rgba8([(x * 3 + seed) as u8, (y * 4) as u8, (x + y) as u8, a]);
                let ba = if (x / 8 + y / 8 + seed) % 3 == 0 { 0 } else { (((x * 2 + y) % 255) + 1) as u8 };
                base.0[i] = from_rgba8([(y * 2) as u8, (x * 5) as u8, (x * y) as u8, ba]);
                let dx = (x - 32) as f32;
                let dy = (y - 32) as f32;
                let rd = (dx * dx + dy * dy).sqrt() / 32.0;
                let a01 = (1.0 - rd).clamp(0.0, 1.0);
                cov.0[i] = (a01 * paint_core::pixel::ONE as f32 + 0.5) as u16;
            }
            (pig, base, cov)
        };
        let (p0, b0, c0) = make(1);
        let (p1, _b1, c1) = make(2);
        let (p2, b2, c2) = make(3);
        let mut jobs = Vec::new();
        let mut maps = Vec::new();
        for (key, pig, base, cov) in [((0, 0), p0, Some(b0), c0), ((1, 0), p1, None, c1), ((2, 0), p2, Some(b2), c2)] {
            let mut map = paint_core::tile::MaskMap::new();
            map.tiles.insert(key, cov);
            jobs.push(gpu_wet::Job { key, pigment: pig, base, cov: gpu_wet::coverage_window(&map, key, r), sel: None });
            maps.push(map);
        }
        if g.submit(&jobs, &wet) != gpu_wet::Submit::Submitted {
            return;
        }
        let mut got = None;
        for _ in 0..400 {
            if let Some(t) = g.take() {
                got = Some(t);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let Some(gpu_tiles) = got else { return };
        let mut report = String::new();
        let mut worst_all = 0i32;
        for ((j, map), (_key, gt)) in jobs.iter().zip(maps.iter()).zip(gpu_tiles.iter()) {
            let cpu = paint_core::layer::wet_preview_tile(&j.pigment, j.base.as_ref(), j.key, map, &wet, paint_core::wetedge::Phase::Preview, j.sel.as_ref());
            let mut worst = 0i32;
            let mut at = 0usize;
            for i in 0..paint_core::tile::TILE_LEN {
                for c in 0..4 {
                    let d = (gt.0[i][c] as i32 - cpu.0[i][c] as i32).abs();
                    if d > worst {
                        worst = d;
                        at = i * 4 + c;
                    }
                }
            }
            let i = at / 4;
            let x = (i % 64) as i32;
            let y = (i / 64) as i32;
            let gx = j.key.0 * paint_core::tile::TILE + x;
            let gy = j.key.1 * paint_core::tile::TILE + y;
            let a = map.get(gx, gy) as f32 / paint_core::pixel::ONE as f32;
            let edge = paint_core::wetedge::edge_at(map, gx, gy, r, a);
            let out_a = wet.alpha(a, edge, paint_core::wetedge::Phase::Preview);
            report.push_str(&format!(
                "плитка {:?}: макс. разница {worst} (пиксель {x},{y}, канал {})\n  краска {:?}\n  основа {:?}\n  покрытие {a:.4} -> {out_a:.4}, край {edge:.4}, d={r}\n  процессор {:?}\n  видеокарта {:?}\n", // не перевод
                j.key,
                at % 4,
                j.pigment.0[i],
                j.base.as_ref().map(|b| b.0[i]),
                cpu.0[i],
                gt.0[i]
            ));
            worst_all = worst_all.max(worst);
        }
        report.push_str(&format!("worst={worst_all}\n"));
        let _ = std::fs::write(path, report);
        eprintln!("wet check: worst={worst_all}");
    }

    /// `PAINT_FRAMES`: итог штриха в stderr — кадры, среднее, 95 % и худший, доля счёта штриха.
    fn report_frames(&mut self) {        let Some(s) = &self.frame_stats else { return };
        let mut s = s.borrow_mut();
        if s.frames.is_empty() {
            return;
        }
        let mut f = s.frames.clone();
        f.sort_by(|a, b| a.total_cmp(b));
        let n = f.len();
        let avg = f.iter().sum::<f32>() / n as f32;
        let paint = s.paint.iter().sum::<f32>() / n as f32;
        let slow = f.iter().filter(|v| **v > 33.0).count();
        let render = s.renders.iter().sum::<f32>() / n as f32;
        let render_max = s.renders.iter().cloned().fold(0.0, f32::max);
        let gap = if s.gaps.is_empty() {
            String::new()
        } else {
            let g = s.gaps.clone();
            let ga = g.iter().sum::<f32>() / g.len() as f32;
            let mut gs = g.clone();
            gs.sort_by(|a, b| a.total_cmp(b));
            format!(" gap_avg={ga:.1} gap_p95={:.1}", gs[(gs.len() * 95 / 100).min(gs.len() - 1)])
        };
        crate::dlog::line(format!(
            "FRAMES n={n} moves={} avg={avg:.1} p95={:.1} max={:.1} >33ms={slow} paint_avg={paint:.1} paint_max={:.1} render_avg={render:.1} render_max={render_max:.1} upload_avg={:.1} add_avg={:.1}{gap}",
            s.moves,
            f[(n * 95 / 100).min(n - 1)],
            f[n - 1],
            s.paint.iter().cloned().fold(0.0, f32::max),
            s.upload / n as f32,
            s.add / n as f32
        ));
        *s = FrameStats::default();
    }

    fn end_stroke(&mut self) {
        self.pending_start = None;
        self.shift_lock = None;
        if self.live.is_some() {
            self.hook_flush();
        }
        // перо поднято — остаток очереди дорисовать
        self.drain_points(None);
        self.report_frames();
        if let Some((_, shapes)) = self.shape_node.take() {
            if std::mem::take(&mut self.shape_moved) {
                self.store_shapes(shapes);
            }
            return;
        }
        if let Some((a, b)) = self.shape_drag.take() {
            self.commit_shape(a, b);
            return;
        }
        if let Some(e) = self.line_edit.take() {
            // показ шёл без истории — вернуть исходные пиксели и записать правку одной записью
            let keys = self.doc.set_layer_pixels(&e.path, e.orig_pixels);
            self.invalidate(keys);
            if let (Some(n), false, LineTool::Edit) = (e.node, e.moved, self.line_tool) {
                // щелчок по узлу «Правкой» — выделить его или снять (как режим Select в SAI)
                let raw = self.doc.layer(&e.path).and_then(|l| l.vector.as_ref()).map(|v| raw_hash(&v.raw)).unwrap_or(0);
                let sel = match self.cp_sel.take() {
                    Some(s) if s.path == e.path && s.raw == raw => s,
                    _ => CpSelection { path: e.path.clone(), raw, nodes: Default::default() },
                };
                let mut sel = sel;
                if !sel.nodes.remove(&n) {
                    sel.nodes.insert(n);
                }
                self.cp_sel = Some(sel);
            }
            if e.changed {
                let raw = paint_formats::sai2_vector::write(&e.shapes, true);
                // узлы только сдвинулись — их выделение остаётся в силе
                if let Some(sel) = self.cp_sel.as_mut().filter(|s| s.path == e.path && matches!(self.line_tool, LineTool::Edit | LineTool::Pressure)) {
                    sel.raw = raw_hash(&raw);
                }
                let pixels = paint_formats::linework::render_shapes(&e.shapes);
                let keys = self.doc.set_vector_layer(&e.path, paint_core::layer::VectorData { kind: *b"liwk", raw }, pixels);
                self.invalidate(keys);
                self.thumbs.clear();
                self.dirty = true;
            }
            return;
        }
        if let Some(mut pts) = self.line_stroke.take() {
            for q in self.smoother.finish() {
                pts.push(paint_core::vectorize::StrokePoint { at: [q.x as f64, q.y as f64], pressure: q.pressure as f64 });
            }
            self.commit_line(&pts);
            return;
        }
        if let Some((mut st, orig, target)) = self.mask_stroke.take() {
            for q in self.smoother.finish() {
                st.add_point(q);
            }
            let path = self.selected.clone();
            let keys = self.doc.mask_stroke_preview(&path, &orig.hide, &st.mask, target);
            self.invalidate(keys);
            self.doc.mask_stroke_commit(&path, orig);
            self.thumbs.clear();
            self.dirty = true;
            return;
        }
        if let Some((mut s, _)) = self.sel_stroke.take() {
            for q in self.smoother.finish() {
                s.add_point(q);
            }
            let mode = if self.sel_eraser() { Combine::Subtract } else { Combine::Add };
            self.apply_selection(&s.mask, mode);
            return;
        }
        let Some(mut live) = self.live.take() else {
            return;
        };
        self.thumbs.clear();
        self.dirty = true;
        // прямой штрих сглаживателю не отдавался
        if self.line_from.take().is_none() {
            for p in self.smoother.finish() {
                live.stroke.add_point(p);
            }
        }
        self.last_end = self.last_point;
        let live_uid = self.doc.layer(&live.path).map(|l| l.uid);
        let keys = self.doc.live_finish(live);
        // Некоторые плитки могли показываться из видеопамяти только как соседи (влажный
        // край/цвет): после фиксации их слот в атласе тоже нужно перезалить финальными
        // пикселями слоя, иначе они останутся с предпросмотром (в т.ч. после отмены).
        let mut preview_keys: Vec<Key> = self.gpu_live_preview_keys.drain().collect();
        preview_keys.sort_unstable();
        if self.gpu_live_active {
            if let Some(uid) = live_uid {
                self.gpu_live_note_layer(uid, &keys);
                if !preview_keys.is_empty() {
                    self.gpu_live_note_layer(uid, &preview_keys);
                }
            }
            self.gpu_live_end_frame = true;
        }
        self.invalidate(keys);
    }

    /// Инструмент слоя контура в точке `p` (ластик, толщина, цвет — по пути под точкой; узлы и
    /// нажим — по захваченному узлу). Показ — без истории.
    fn line_apply(&mut self, tool: LineTool, p: InputPoint) {
        use paint_formats::linework as lw;
        let reach = 4.0 / self.zoom as f64;
        let size = self.brushes[self.brush].params.size;
        let c = self.color();
        let Some(e) = self.line_edit.as_mut() else { return };
        let (x, y) = (p.x as f64, p.y as f64);
        let mut now = false;
        match tool {
            LineTool::Eraser => {
                while let Some((si, pi)) = lw::hit(&e.shapes, x, y, reach) {
                    lw::delete_path(&mut e.shapes, si, pi);
                    now = true;
                }
            }
            LineTool::Weight => {
                if let Some((si, _)) = lw::hit(&e.shapes, x, y, reach) {
                    lw::set_size(&mut e.shapes, si, size);
                    now = true;
                }
            }
            LineTool::Color => {
                if let Some((si, _)) = lw::hit(&e.shapes, x, y, reach) {
                    lw::set_color(&mut e.shapes, si, [c.r(), c.g(), c.b()]);
                    now = true;
                }
            }
            LineTool::Edit => {
                let (dx, dy) = (x - e.start[0], y - e.start[1]);
                // дрожь пера при щелчке — не сдвиг (щелчок выделяет узел)
                e.moved |= dx.hypot(dy) > 2.0 / self.zoom as f64;
                if let (Some(n), true) = (e.node, e.moved) {
                    if e.group.is_empty() {
                        lw::move_node(&mut e.shapes, n, x, y);
                    } else {
                        for &(k, at) in &e.group {
                            lw::move_node(&mut e.shapes, k, at[0] + dx, at[1] + dy);
                        }
                    }
                    now = true;
                }
            }
            LineTool::Pressure => {
                if let Some(n) = e.node {
                    // вверх — сильнее, вниз — слабее; 100 px — весь размах
                    let w = e.start_weight - (p.y - e.start_y) / 100.0;
                    lw::set_node_pressure(&mut e.shapes, n, w);
                    now = true;
                }
            }
            LineTool::Pen | LineTool::Line | LineTool::Curve => {}
        }
        e.changed |= now;
        // слой перерисуется раз за кадр (`render_line_edit`), а не на каждое движение пера
        e.stale |= now;
    }

    /// Показ правки контура: слой — по рабочим кривым, если они менялись с прошлого кадра.
    fn render_line_edit(&mut self) {
        let Some(e) = self.line_edit.as_mut().filter(|e| e.stale) else { return };
        e.stale = false;
        let pixels = paint_formats::linework::render_shapes(&e.shapes);
        let path = e.path.clone();
        let keys = self.doc.set_layer_pixels(&path, pixels);
        self.invalidate(keys);
    }

    /// Фигура в рамке a–b на слое фигур (одна запись истории).
    fn commit_shape(&mut self, a: Vec2, b: Vec2) {
        if (a.x - b.x).abs() < 1.0 || (a.y - b.y).abs() < 1.0 {
            return;
        }
        let path = self.selected.clone();
        let Some(layer) = self.doc.layer(&path) else { return };
        let Some(v) = &layer.vector else { return };
        let c = self.color();
        let (x0, x1) = (a.x.min(b.x) as f64, a.x.max(b.x) as f64);
        let (y0, y1) = (a.y.min(b.y) as f64, a.y.max(b.y) as f64);
        let raw = match paint_formats::linework::append_shape(&v.raw, self.shape_kind, x0, y0, x1, y1, [c.r(), c.g(), c.b()]) {
            Ok(r) => r,
            Err(e) => {
                self.status = trf("Не удалось добавить фигуру: {0}", &[&e]);
                return;
            }
        };
        match paint_formats::sai2_vector::parse(&raw, false) {
            Ok(shapes) => {
                let pixels = paint_formats::linework::render_layer_shapes(&shapes, false);
                let keys = self.doc.set_vector_layer(&path, paint_core::layer::VectorData { kind: *b"shap", raw }, pixels);
                self.invalidate(keys);
                self.thumbs.clear();
                self.dirty = true;
            }
            Err(e) => self.status = trf("Не удалось добавить фигуру: {0}", &[&e]),
        }
    }

    /// Раскраска по контуру (`paint_core::colorize`): подсказки — цветные пятна текущего слоя,
    /// контур — сведение остальных видимых слоёв. Результат — новый слой «Умножение» под текущим
    /// (одна запись истории); слой подсказок не меняется.
    /// Холст больше, чем сводится одним буфером (2^29 точек): действие, которому нужна вся
    /// картинка сразу, вместо падения пишет об этом в строке состояния.
    pub(crate) fn too_big_for_whole(&mut self) -> bool {
        if self.doc.fits_flat() {
            return false;
        }
        self.status = trf("Холст {0}×{1} слишком велик для этого действия: нужно больше 2 ГБ памяти разом", &[&self.doc.width, &self.doc.height]);
        true
    }

    fn colorize_by_lines(&mut self) {
        if self.too_big_for_whole() {
            return;
        }
        let Some(hints) = self.doc.layer(&self.selected).filter(|l| l.children.is_none()) else { return };
        let (w, h) = (self.doc.width as usize, self.doc.height as usize);
        let mut hint_rgba = vec![0u8; w * h * 4];
        if let Some((x0, y0, x1, y1)) = paint_core::selection::content_bounds(&hints.pixels) {
            for y in y0.max(0)..y1.min(h as i32) {
                for x in x0.max(0)..x1.min(w as i32) {
                    let i = (y as usize * w + x as usize) * 4;
                    hint_rgba[i..i + 4].copy_from_slice(&paint_core::pixel::to_rgba8(hints.pixels.get(x, y)));
                }
            }
        }
        let mut probe = paint_core::Document::new(self.doc.width, self.doc.height);
        probe.effect_color = self.doc.effect_color;
        probe.layers = self.doc.layers.clone();
        if let Some(l) = probe.layer_mut(&self.selected) {
            l.visible = false;
        }
        let Some((rgba, n)) = paint_core::colorize::colorize(&probe.flatten_clear(), &hint_rgba, w, h, 3) else {
            self.status = tr("Нет подсказок: поставьте на текущем слое цветные пятна в областях, которые надо залить").to_string();
            return;
        };
        let mut layer = Layer::new(tr("Раскраска"));
        // «Умножение»: линии контура видны сквозь заливку, где бы ни лежал слой
        layer.mode = paint_core::blend::BlendMode::Multiply;
        for (i, c) in rgba.as_chunks::<4>().0.iter().enumerate() {
            if c[3] != 0 {
                layer.pixels.set((i % w) as i32, (i / w) as i32, paint_core::pixel::from_rgba8(*c));
            }
        }
        let path = self.selected.clone();
        let keys = self.doc.insert_layer(&path, layer);
        self.selected = path;
        self.after_structure(keys);
        self.status = trf("Раскраска: {0} цветов, новый слой под подсказками", &[&n]);
    }

    /// Новый слой фигур над текущим.
    fn add_shape_layer(&mut self) {
        self.rec(actions::Step::NewLayer(3));
        let mut path = self.selected.clone();
        let index = path.pop().map_or(0, |i| i + 1);
        let n = count_layers(&self.doc.layers) + 1;
        let mut layer = Layer::new(&trf("Фигуры{0}", &[&n]));
        layer.vector = Some(paint_formats::linework::empty_shapes());
        path.push(index);
        let keys = self.doc.insert_layer(&path, layer);
        self.selected = path;
        self.after_structure(keys);
    }

    /// Правка фигур: «Цвет» — щелчок внутри фигуры, «Узлы» — как на слое контура.
    fn begin_shape_edit(&mut self, p: InputPoint) {
        let Some(layer) = self.doc.layer(&self.selected) else { return };
        let Some(v) = &layer.vector else { return };
        let shapes = match paint_formats::sai2_vector::parse(&v.raw, false) {
            Ok(s) => s,
            Err(e) => {
                self.status = trf("Кривые слоя не прочитаны: {0}", &[&e]);
                return;
            }
        };
        use paint_formats::linework as lw;
        let (x, y) = (p.x as f64, p.y as f64);
        if self.shape_tool == ShapeTool::Color {
            let Some(si) = lw::hit_fill(&shapes, x, y) else { return };
            let c = self.color();
            let mut shapes = shapes;
            lw::set_color(&mut shapes, si, [c.r(), c.g(), c.b()]);
            self.store_shapes(shapes);
            return;
        }
        let reach = 6.0 / self.zoom as f64;
        self.shape_node = lw::hit_node(&shapes, x, y, reach).map(|n| (n, shapes));
    }

    /// Кривые слоя фигур после правки — одной записью истории.
    fn store_shapes(&mut self, shapes: Vec<paint_formats::sai2_vector::Shape>) {
        let raw = paint_formats::sai2_vector::write(&shapes, false);
        let pixels = paint_formats::linework::render_layer_shapes(&shapes, false);
        let path = self.selected.clone();
        let keys = self.doc.set_vector_layer(&path, paint_core::layer::VectorData { kind: *b"shap", raw }, pixels);
        self.invalidate(keys);
        self.thumbs.clear();
        self.dirty = true;
    }

    /// Точка «Линии» или «Кривой»: повторный щелчок на том же месте (двойной) новой не ставит.
    fn plot_point(&mut self, p: InputPoint) {
        let at = [p.x as f64, p.y as f64];
        let near = 2.0 / self.zoom as f64;
        match self.line_plot.as_mut().filter(|(path, _)| *path == self.selected) {
            Some((_, pts)) => {
                if pts.last().is_none_or(|l| (l[0] - at[0]).hypot(l[1] - at[1]) > near) {
                    pts.push(at);
                }
            }
            None => self.line_plot = Some((self.selected.clone(), vec![at])),
        }
    }

    /// Закончить «Линию» или «Кривую» (двойной щелчок, Enter).
    fn finish_plot(&mut self) {
        let Some((path, pts)) = self.line_plot.take() else { return };
        // слой могли запереть или скрыть, пока ставили точки
        let Some(v) = self.doc.layer(&path).filter(|l| l.visible && !l.lock_paint && !l.lock_all).and_then(|l| l.vector.as_ref()) else { return };
        let shap = &v.kind == b"shap";
        if pts.len() < if shap { 3 } else { 2 } {
            self.status = String::from(tr("Нужно больше точек"));
            return;
        }
        if shap {
            let c = self.color();
            match paint_formats::linework::append_plot(&v.raw, &pts, true, [c.r(), c.g(), c.b()]).and_then(|raw| Ok((paint_formats::sai2_vector::parse(&raw, false)?, raw))) {
                Ok((shapes, _)) => self.store_shapes(shapes),
                Err(e) => self.status = trf("Не удалось добавить кривую: {0}", &[&e]),
            }
            return;
        }
        let nodes = paint_formats::linework::plot_nodes(&pts, self.line_tool == LineTool::Curve, false);
        self.commit_nodes(&nodes, false);
    }

    /// Штрих пера на слое контура → кривая, добавленная к кривым слоя (одна запись истории).
    fn commit_line(&mut self, pts: &[paint_core::vectorize::StrokePoint]) {
        // нажим — как настроено у кисти: мин. размер или постоянная толщина
        let b = &self.brushes[self.brush].params;
        let (by_pressure, min) = (b.size_by_pressure, b.min_size as f64);
        let pts: Vec<_> = pts.iter().map(|q| paint_core::vectorize::StrokePoint { at: q.at, pressure: if by_pressure { min + (1.0 - min) * q.pressure } else { 1.0 } }).collect();
        let Some((nodes, closed)) = paint_core::vectorize::vectorize(&pts, 1.0) else {
            self.status = String::from(tr("Штрих слишком короткий для кривой"));
            return;
        };
        self.commit_nodes(&nodes, closed);
    }

    fn commit_nodes(&mut self, nodes: &[paint_core::vectorize::PathNode], closed: bool) {
        let path = self.selected.clone();
        let Some(layer) = self.doc.layer(&path) else { return };
        let Some(v) = &layer.vector else { return };
        let b = &self.brushes[self.brush].params;
        let c = self.color();
        let step = paint_core::brush::HARDNESS_STEPS.iter().position(|h| (h - b.hardness).abs() < 0.01).unwrap_or(4) as u32;
        let st = paint_formats::linework::LineStyle { rgb: [c.r(), c.g(), c.b()], size: b.size, density: b.density, hardness: step };
        let raw = match paint_formats::linework::append(&v.raw, nodes, closed, &st) {
            Ok(r) => r,
            Err(e) => {
                self.status = trf("Не удалось добавить кривую: {0}", &[&e]);
                return;
            }
        };
        let mut probe = layer.clone();
        probe.vector = Some(paint_core::layer::VectorData { kind: *b"liwk", raw: raw.clone() });
        match paint_formats::linework::render(&probe) {
            Ok(pixels) => {
                let keys = self.doc.set_vector_layer(&path, paint_core::layer::VectorData { kind: *b"liwk", raw }, pixels);
                self.invalidate(keys);
                self.thumbs.clear();
                self.dirty = true;
                self.status = trf("Кривая: узлов {0}", &[&nodes.len()]);
            }
            Err(e) => self.status = trf("Не удалось нарисовать кривую: {0}", &[&e]),
        }
    }

    fn undo(&mut self) {
        self.s3d_finish();
        // Незакоммиченная пластика отменяется целиком: возвращаем исходные пиксели сессии.
        if self.liquify_session.as_ref().is_some_and(|s| s.changed) {
            self.liquify_cancel();
            return;
        }
        // Незакоммиченный листок сначала становится одной записью, затем обычная отмена.
        if self.willow_session.as_ref().is_some_and(|s| s.changed) {
            self.willow_commit();
        }
        if let Some((_, pts)) = self.line_plot.as_mut() {
            pts.pop();
            if pts.is_empty() {
                self.line_plot = None;
            }
            return;
        }
        if self.gradient.is_some() {
            self.finish_gradient(false);
            return;
        }
        if self.filter.is_some() {
            self.finish_filter(false);
            return;
        }
        if self.transform.is_some() {
            self.finish_transform(false);
            return;
        }
        let size = (self.doc.width, self.doc.height);
        if let Some(mut keys) = self.doc.undo() {
            keys.extend(self.doc.update_puppets());
            self.willow_drop_session();
            self.after_structure(keys);
        }
        if size != (self.doc.width, self.doc.height) {
            self.fit_pending = true;
            self.invalidate_all();
        }
        self.sel_dirty = true;
    }

    fn redo(&mut self) {
        self.s3d_finish();
        if self.transform.is_some() {
            return;
        }
        let size = (self.doc.width, self.doc.height);
        if let Some(mut keys) = self.doc.redo() {
            keys.extend(self.doc.update_puppets());
            self.willow_drop_session();
            self.after_structure(keys);
        }
        if size != (self.doc.width, self.doc.height) {
            self.fit_pending = true;
            self.invalidate_all();
        }
        self.sel_dirty = true;
    }

    /// Соединить новую область с выделением и обновить показ.
    fn apply_selection(&mut self, area: &paint_core::tile::MaskMap, mode: Combine) {
        self.doc.select(area, mode);
        self.sel_dirty = true;
        self.status = if self.doc.selection.is_empty() {
            tr("Выделение снято").to_string()
        } else {
            let (x0, y0, x1, y1) = self.doc.selection.bounds().unwrap_or_default();
            trf("Выделение {0}×{1} в ({2}, {3})", &[&(x1 - x0), &(y1 - y0), &x0, &y0])
        };
    }

    fn deselect(&mut self) {
        self.rec(actions::Step::Deselect);
        self.doc.deselect();
        self.sel_dirty = true;
    }

    /// Выбрать слой выше или ниже в списке (как «Select Forward/Backward Layer» в SAI).
    fn select_neighbor_layer(&mut self, up: bool) {
        let mut flat = Vec::new();
        fn walk(layers: &[Layer], path: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
            for (i, l) in layers.iter().enumerate() {
                path.push(i);
                out.push(path.clone());
                if let Some(ch) = &l.children {
                    walk(ch, path, out);
                }
                path.pop();
            }
        }
        walk(&self.doc.layers, &mut Vec::new(), &mut flat);
        // в списке сверху вниз — обратный порядок обхода
        flat.reverse();
        let Some(i) = flat.iter().position(|p| *p == self.selected) else { return };
        let j = if up { i.checked_sub(1) } else { (i + 1 < flat.len()).then_some(i + 1) };
        if let Some(j) = j {
            self.selected = flat[j].clone();
        }
    }

    /// Слой на передний (`front`) или задний план своей стопки.
    fn layer_to_end(&mut self, front: bool) {
        let Some((&last, parent)) = self.selected.split_last() else { return };
        let len = if parent.is_empty() { self.doc.layers.len() } else { self.doc.layer(parent).and_then(|l| l.children.as_ref()).map_or(0, Vec::len) };
        let delta = if front { len as isize - 1 - last as isize } else { -(last as isize) };
        if let Some((p, keys)) = self.doc.move_layer(&self.selected.clone(), delta) {
            self.selected = p;
            self.after_structure(keys);
        }
    }

    /// «Показать только этот слой» (Show Alone в SAI): остальные прячутся; повтор — всё как было.
    fn show_alone(&mut self) {
        let keep = self.selected.clone();
        self.show_alone_of(keep);
    }

    /// «Открыть/закрыть папку слоёв» (Alt+\, как в SAI): текущая папка, а у слоя — его папка.
    fn toggle_folder(&mut self, ctx: &egui::Context) {
        let Some(id) = self.layers_ui else { return };
        let Some(path) = (1..=self.selected.len()).rev().map(|n| self.selected[..n].to_vec()).find(|p| self.doc.layer(p).is_some_and(|l| l.children.is_some())) else { return };
        let fid = id.with(("folder", path.clone()));
        let open = ctx.data_mut(|d| {
            let v = d.get_persisted_mut_or(fid, false);
            *v = !*v;
            *v
        });
        // папка закрылась, а текущим был слой внутри — текущей становится сама папка
        if !open && self.selected.len() > path.len() {
            self.selected = path;
        }
    }

    /// Отмеченная папка (Ctrl + щелчок по глазу), в которой лежит текущий слой (или он сам).
    fn marked_folder(&self) -> Option<Vec<usize>> {
        (1..=self.selected.len()).rev().map(|n| self.selected[..n].to_vec()).find(|p| self.doc.layer(p).is_some_and(|l| l.children.is_some() && l.marked))
    }

    /// «Отметить папку для видимости» (Mark Layer Folder for Visibility Change в SAI): текущая
    /// папка, а у слоя — его папка; повтор снимает отметку.
    fn mark_folder(&mut self) {
        let path = (1..=self.selected.len()).rev().map(|n| self.selected[..n].to_vec()).find(|p| self.doc.layer(p).is_some_and(|l| l.children.is_some()));
        match path.and_then(|p| self.doc.layer_mut(&p)) {
            Some(l) => l.marked = !l.marked,
            None => self.status = String::from(tr("Текущий слой не в папке — отмечать нечего")),
        }
    }

    /// «Показать/скрыть отмеченную папку» и «Показать только отмеченную папку» (как в SAI).
    fn marked_folder_visibility(&mut self, alone: bool) {
        let Some(path) = self.marked_folder() else {
            self.status = String::from(tr("Нет отмеченной папки над текущим слоем (Ctrl + щелчок по глазу папки)"));
            return;
        };
        if alone {
            self.show_alone_of(path);
        } else if let Some(l) = self.doc.layer_mut(&path) {
            l.visible = !l.visible;
            self.refresh_layer(&path);
            self.dirty = true;
        }
    }

    fn show_alone_of(&mut self, keep: Vec<usize>) {
        fn walk(layers: &mut [Layer], path: &mut Vec<usize>, keep: &[usize], saved: &mut Vec<(Vec<usize>, bool)>) {
            for (i, l) in layers.iter_mut().enumerate() {
                path.push(i);
                saved.push((path.clone(), l.visible));
                // видны сам слой, его папки-родители и всё внутри него
                l.visible = keep.starts_with(path) || path.starts_with(keep);
                if let Some(ch) = l.children.as_mut() {
                    walk(ch, path, keep, saved);
                }
                path.pop();
            }
        }
        if let Some(saved) = self.solo.take() {
            for (p, v) in saved {
                if let Some(l) = self.doc.layer_mut(&p) {
                    l.visible = v;
                }
            }
        } else {
            let mut saved = Vec::new();
            walk(&mut self.doc.layers, &mut Vec::new(), &keep, &mut saved);
            self.solo = Some(saved);
        }
        self.clear_full_tiles();
        self.refresh_all();
    }

    /// «Закрыть все виды» (Close All Views в SAI): закрываются все вкладки по очереди; о
    /// несохранённом спрашивается, «Отмена» останавливает. Остаётся пустой холст.
    fn close_all_views(&mut self) {
        self.closing_all = true;
        self.close_all_step();
    }

    /// Следующий шаг «Закрыть все виды» (пока окно вопроса закрыто).
    fn close_all_step(&mut self) {
        while self.closing_all && self.close_ask.is_none() {
            let pristine = self.views.len() == 1 && self.file.is_none() && !self.dirty && !self.doc.can_undo();
            if pristine {
                self.closing_all = false;
                break;
            }
            let before = (self.views.len(), self.tabs.len());
            self.request_close_view(self.active_view);
            // последний холст закрывается в новый пустой — дальше закрывать нечего
            if self.close_ask.is_none() && (self.views.len(), self.tabs.len()) == before {
                self.closing_all = false;
            }
        }
    }

    /// Повернуть слой на 90° (`cw`) или отразить (`horizontal`) — из меню «Слой» и с панели.
    fn layer_turn(&mut self, cw: Option<bool>, horizontal: Option<bool>) {
        self.rec(actions::Step::LayerTurn(cw, horizontal));
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        let path = self.selected.clone();
        let keys = match (cw, horizontal) {
            (Some(cw), _) => self.doc.rotate_layer(&path, cw),
            (_, Some(h)) => self.doc.flip_layer(&path, h),
            _ => return,
        };
        self.invalidate(keys);
        self.sel_dirty = true;
        self.thumbs.clear();
        self.dirty = true;
    }

    /// Кнопки на панели для инструментов выделения, перемещения, вида и пипетки (по образцу
    /// параметров инструментов Krita и GIMP; в SAI этих кнопок нет — только сочетания клавиш).
    fn tool_buttons(&mut self, ui: &mut egui::Ui) {
        let b = Vec2::splat(22.0);
        match self.tool {
            Tool::Marquee | Tool::Lasso | Tool::Wand => {
                ui.horizontal(|ui| {
                    ui.label(tr("Режим:"));
                    for (m, g, tip) in [
                        (Combine::Replace, "sel_replace", tr("Заменить")),
                        (Combine::Add, "sel_add", tr("Добавить (Shift)")),
                        (Combine::Subtract, "sel_sub", tr("Вычесть (Alt)")),
                        (Combine::Intersect, "sel_int", tr("Пересечь (Shift+Alt)")),
                    ] {
                        if sai_ui::icon_button(ui, b, self.sel_mode == m, true, tip, |p, r, c| sai_ui::glyph(p, r, c, g)).clicked() {
                            self.sel_mode = m;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui.small_button(tr("Всё")).on_hover_text(tr("Выделить всё")).clicked() {
                        self.select_all();
                    }
                    if ui.small_button(tr("Снять")).on_hover_text(tr("Снять выделение")).clicked() {
                        self.deselect();
                    }
                    if ui.small_button(tr("Инвертировать")).clicked() {
                        self.invert_selection();
                    }
                });
            }
            Tool::Move => {
                ui.horizontal(|ui| {
                    ui.label(tr("Слой:"));
                    let tips = [tr("Отразить слой по горизонтали"), tr("Отразить слой по вертикали"), tr("Повернуть слой на 90° против часовой"), tr("Повернуть слой на 90° по часовой")];
                    for (i, (g, tip)) in ["flip_h", "flip_v", "ccw", "cw"].into_iter().zip(tips).enumerate() {
                        if sai_ui::icon_button(ui, b, false, true, tip, |p, r, c| sai_ui::glyph(p, r, c, g)).clicked() {
                            match i {
                                0 => self.layer_turn(None, Some(true)),
                                1 => self.layer_turn(None, Some(false)),
                                2 => self.layer_turn(Some(false), None),
                                _ => self.layer_turn(Some(true), None),
                            }
                        }
                    }
                });
            }
            Tool::Zoom | Tool::Hand | Tool::RotateView => {
                ui.horizontal(|ui| {
                    if sai_ui::icon_button(ui, b, false, true, tr("Мельче"), |p, r, c| sai_ui::glyph(p, r, c, "minus")).clicked() {
                        self.set_zoom(self.zoom / 1.5);
                    }
                    if sai_ui::icon_button(ui, b, false, true, tr("Крупнее"), |p, r, c| sai_ui::glyph(p, r, c, "plus")).clicked() {
                        self.set_zoom(self.zoom * 1.5);
                    }
                    if ui.small_button("100%").clicked() {
                        self.set_zoom(1.0 / self.ppp);
                    }
                    if ui.small_button(tr("По окну")).clicked() {
                        self.fit_pending = true;
                    }
                });
                ui.horizontal(|ui| {
                    for (g, tip, step) in [("ccw", tr("Повернуть вид против часовой"), -15.0), ("cw", tr("Повернуть вид по часовой"), 15.0), ("reset", tr("Сбросить угол вида"), 0.0)] {
                        if sai_ui::icon_button(ui, b, false, true, tip, |p, r, c| sai_ui::glyph(p, r, c, g)).clicked() {
                            self.rotate_view(step);
                        }
                    }
                    if sai_ui::icon_button(ui, b, self.view_flip, true, tr("Зеркало вида"), |p, r, c| sai_ui::glyph(p, r, c, "flip")).clicked() {
                        self.view_flip = !self.view_flip;
                    }
                    if ui.small_button(tr("Сбросить положение")).clicked() {
                        self.reset_view_position();
                    }
                });
            }
            Tool::Picker => {
                ui.checkbox(&mut self.pick_layer, tr("Только текущий слой"));
            }
            _ => return,
        }
        ui.add_space(4.0);
    }

    fn select_all(&mut self) {
        self.rec(actions::Step::SelectAll);
        self.doc.select_all();
        self.sel_dirty = true;
    }

    fn invert_selection(&mut self) {
        self.rec(actions::Step::InvertSelection);
        self.doc.invert_selection();
        self.sel_dirty = true;
    }

    fn begin_move(&mut self, at: Vec2) {
        if self.filter.is_some() {
            return;
        }
        let Some(layer) = self.doc.layer(&self.selected) else { return };
        if layer.children.is_some() || !layer.visible || !layer.movable() {
            self.status = String::from(tr("Двигать можно видимый обычный слой без запрета перемещения"));
            return;
        }
        self.move_drag = Some(MoveDrag {
            path: self.selected.clone(),
            start: at,
            original: layer.pixels.clone(),
            orig_mask: self.doc.mask_snapshot(&self.selected),
            orig_sel: self.doc.selection.clone(),
            offset: (0, 0),
        });
    }

    fn update_move(&mut self, at: Vec2) {
        let Some(d) = self.move_drag.as_mut() else { return };
        let off = ((at.x - d.start.x).round() as i32, (at.y - d.start.y).round() as i32);
        if off == d.offset {
            return;
        }
        d.offset = off;
        let keys = self.doc.move_preview(&d.path, &d.original, d.orig_mask.as_ref(), &d.orig_sel, off.0, off.1);
        self.status = trf("Сдвиг: {0}, {1}", &[&off.0, &off.1]);
        self.sel_dirty = true;
        self.invalidate(keys);
    }

    fn end_move(&mut self) {
        let Some(d) = self.move_drag.take() else { return };
        self.doc.move_commit(&d.path, d.original, d.orig_mask, d.orig_sel);
        self.thumbs.clear();
        self.dirty = true;
    }

    /// Начать трансформацию (Ctrl+T): выделенное или всё содержимое текущего слоя.
    fn begin_transform(&mut self) {
        if self.filter.is_some() {
            return;
        }
        let Some(layer) = self.doc.layer(&self.selected) else { return };
        if layer.children.is_some() || !layer.visible || !layer.movable() {
            self.status = String::from(tr("Трансформировать можно видимый обычный слой без запрета перемещения"));
            return;
        }
        let sel = self.doc.selection.clone();
        let bounds = if sel.mask.tiles.is_empty() { paint_core::selection::content_bounds(&layer.pixels) } else { sel.bounds() };
        let Some((x0, y0, x1, y1)) = bounds else {
            self.status = String::from(tr("На слое нечего трансформировать"));
            return;
        };
        let src = [x0 as f64, y0 as f64, x1 as f64, y1 as f64];
        let (cx, cy) = ((src[0] + src[2]) / 2.0, (src[1] + src[3]) / 2.0);
        self.transform = Some(Transform {
            path: self.selected.clone(),
            original: layer.pixels.clone(),
            orig_mask: self.doc.mask_snapshot(&self.selected),
            orig_sel: sel,
            src,
            edges: [src[0] - cx, src[1] - cy, src[2] - cx, src[3] - cy],
            angle: 0.0,
            shift: [0.0, 0.0],
            drag: None,
            mode: paint_core::resample::Mode::Bilinear,
            dirty: false,
            quad: None,
            perspective: self.transform_perspective as f64 / 100.0,
            grid: None,
        });
        self.ensure_grid();
        self.status = String::from(tr("Трансформация: углы и стороны — размер, Ctrl + угол — свободная деформация, внутри — сдвиг, снаружи — поворот; Enter — применить, Esc — отмена"));
    }

    /// Режим «Решётка» или «Сетка»: поставить сетку на источник (если рамку уже двигали —
    /// сначала применить её, дальше деформировать результат), или снять её в других режимах.
    fn ensure_grid(&mut self) {
        let kind = self.transform_kind.grid();
        let (cols, rows, blend) = (self.grid_div[0] as usize, self.grid_div[1] as usize, self.grid_blend);
        let Some(t) = self.transform.as_mut() else { return };
        match kind {
            None => {
                if t.grid.take().is_some() {
                    // деформацию сеткой применить — дальше рамка работает с её итогом
                    self.finish_transform(true);
                    self.begin_transform();
                }
            }
            Some(k) => {
                let same = t.grid.as_ref().is_some_and(|g| g.kind == k && g.cols == cols && g.rows == rows);
                if same {
                    if let Some(g) = t.grid.as_mut() {
                        if g.blend != blend {
                            g.blend = blend;
                            t.dirty = true;
                        }
                    }
                    return;
                }
                let moved = t.grid.as_ref().is_some_and(|g| *g != paint_core::gridwarp::GridWarp::new(g.src, g.cols, g.rows, g.kind)) || !t.untouched();
                if moved {
                    self.finish_transform(true);
                    self.begin_transform();
                    return;
                }
                let mut g = paint_core::gridwarp::GridWarp::new(t.src, cols, rows, k);
                g.blend = blend;
                t.grid = Some(g);
                t.dirty = true;
            }
        }
    }

    /// Пересчитать показ трансформации (во время протяжки — быстрым билинейным способом).
    fn update_transform(&mut self, fast: bool) {
        let Some(t) = self.transform.as_mut() else { return };
        t.dirty = false;
        let mode = if fast { paint_core::resample::Mode::Bilinear } else { t.mode };
        let keys = match &t.grid {
            Some(g) => self.doc.grid_preview(&t.path, &t.original, t.orig_mask.as_ref(), &t.orig_sel, g, mode),
            None => self.doc.warp_preview(&t.path, &t.original, t.orig_mask.as_ref(), &t.orig_sel, t.warp(), mode),
        };
        self.sel_dirty = true;
        self.invalidate(keys);
    }

    fn finish_transform(&mut self, apply: bool) {
        if apply {
            self.update_transform(false);
        }
        let Some(t) = self.transform.take() else { return };
        if apply {
            self.doc.move_commit(&t.path, t.original, t.orig_mask, t.orig_sel);
            self.dirty = true;
            self.status = String::from(tr("Трансформация применена"));
        } else {
            let keys = self.doc.move_preview(&t.path, &t.original, t.orig_mask.as_ref(), &t.orig_sel, 0, 0);
            self.invalidate(keys);
            self.status = String::from(tr("Трансформация отменена"));
        }
        self.sel_dirty = true;
        self.thumbs.clear();
    }

    /// Действие над всем холстом: применить, показать заново (размер мог измениться).
    fn canvas_op(&mut self, f: impl FnOnce(&mut Document) -> Vec<Key>) {
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        f(&mut self.doc);
        self.dirty = true;
        self.fit_pending = true;
        self.invalidate_all();
    }

    /// Открыть фильтр для текущего слоя.
    fn open_filter(&mut self, kind: FilterKind) {
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        if self.filter.is_some() {
            return;
        }
        let Some(layer) = self.doc.layer(&self.selected) else { return };
        if layer.children.is_some() || !layer.paintable() {
            self.status = String::from(tr("Фильтр применяется к обычному слою без запрета рисования"));
            return;
        }
        self.filter = Some(FilterDialog {
            kind,
            hs: Default::default(),
            bc: Default::default(),
            levels: Default::default(),
            curve: Default::default(),
            replace: Default::default(),
            pick_source: kind == FilterKind::ReplaceColor,
            median_r: 1,
            radius: if kind == FilterKind::Unsharp { 2.0 } else { 1.0 },
            amount: 1.0,
            threshold: 0,
            width_px: 1,
            thicken: true,
            dust_size: 8,
            dust_mode: 0,
            ca_radial: true,
            ca_px: 5.0,
            ca_angle: 0.0,
            noise_color: false,
            noise_amount: 0.2,
            tile: 10,
            cell: 20,
            randomness: 0.7,
            tiling: false,
            retro: paint_core::filters::RetroFilm { preset: 0, effect: 0, intensity: 0.6, noise: 0.15 },
            perlin: paint_core::filters::Perlin { scale: 64.0, amplitude: 0.7, attenuation: 0.5, repetition: 4, offset: [0.0, 0.0] },
            motion: paint_core::filters::Streak { strength: 20.0, angle: 0.0, dir: 0, smooth: true },
            radial: paint_core::filters::Streak { strength: 0.1, angle: 0.0, dir: 0, smooth: true },
            spin_angle: 10.0,
            spin_dir: 0,
            lens_radius: 10.0,
            lens_sides: 0,
            lens_highlight: 0.3,
            distort: {
                use paint_core::filters::DistortKind as D;
                let (w, h) = (self.doc.width as f64, self.doc.height as f64);
                let k = if let FilterKind::Distort(k) = kind { k } else { D::Pinch };
                let amount = match k {
                    D::Twirl => 90.0,
                    _ => 0.5,
                };
                paint_core::filters::Distort { kind: k, center: (w / 2.0, h / 2.0), radius: w.min(h) * 0.4, amount, amplitude: 10.0, wavelength: 40.0, angle: 0.0, shape: 0, to_polar: true }
            },
            pencil: paint_core::filters::Pencil { thickness: 3.0, darkness: 0.5, hatching: 0.3, color: false },
            artistic: paint_core::filters::Artistic { radius: 4, levels: 6, edges: 0.6 },
            preview: true,
            path: self.selected.clone(),
            original: Arc::new(layer.pixels.clone()),
            sel: Arc::new(self.doc.selection.clone()),
            dirty: true,
        });
        // прошлые настройки фильтров (окно открывается с ними, как в SAI)
        if let Some(last) = self.filter_last.take() {
            let Some(f) = self.filter.take() else { return };
            let distort = paint_core::filters::Distort {
                kind: f.distort.kind,
                // середина — от прежнего холста, если на этом она вне его
                ..if last.distort.center.0 <= self.doc.width as f64 && last.distort.center.1 <= self.doc.height as f64 { last.distort } else { f.distort }
            };
            self.filter = Some(FilterDialog { kind: f.kind, distort, preview: last.preview, path: f.path, original: f.original, sel: f.sel, dirty: true, ..last });
        }
    }


    /// Пересчитать предпросмотр (или вернуть исходное, если предпросмотр выключен). Счёт идёт в
    /// фоновом потоке — окно не замирает; пока он идёт, новые настройки ждут (берутся последние).
    fn update_filter(&mut self, ctx: &egui::Context) {
        if self.filter_job.as_ref().is_some_and(|j| j.refine) {
            self.filter_job = None;
        }
        if self.filter_job.is_some() {
            return;
        }
        let Some(f) = self.filter.as_mut() else { return };
        f.dirty = false;
        self.filter_gen += 1;
        if !f.preview {
            let (path, pixels) = (f.path.clone(), (*f.original).clone());
            let keys = self.doc.set_layer_pixels(&path, pixels);
            self.invalidate(keys);
            self.filter_shown = None;
            return;
        }
        let (job, w, h, color, ctx) = (f.clone(), self.doc.width, self.doc.height, self.color(), ctx.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // размытие по Гауссу и нерезкая маска — на видеокарте, если окно рисует wgpu
            let gpu = gpu_filter::current().and_then(|g| {
                let sel = &*job.sel;
                let amount = |x: i32, y: i32| sel.amount(x, y);
                match job.kind {
                    FilterKind::GaussianBlur => g.gaussian(&job.original, w, h, job.radius, &amount),
                    FilterKind::Unsharp => {
                        let blurred = g.gaussian(&job.original, w, h, job.radius, &|_: i32, _: i32| paint_core::pixel::ONE)?;
                        Some(paint_core::filters::unsharp_from(&job.original, w, h, job.radius, &blurred, job.amount, job.threshold, &amount))
                    }
                    _ => None,
                }
            });
            let _ = tx.send(match gpu {
                Some(p) => (p, false),
                None => (filter_result(&job, w, h, color), true),
            });
            ctx.request_repaint();
        });
        self.filter_job = Some(FilterJob { gen: self.filter_gen, rx, refine: false });
    }

    /// Готов ли фоновый предпросмотр: показать его, если настройки с тех пор не менялись.
    fn poll_filter(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.filter_job else { return };
        let (pixels, exact) = match job.rx.try_recv() {
            Ok(p) => p,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.filter_job = None;
                return;
            }
        };
        let gen = job.gen;
        self.filter_job = None;
        let Some(f) = self.filter.as_ref() else { return };
        // Настройки уже изменились, пока считался этот кадр: не показываем устаревший
        // предпросмотр (иначе при перетаскивании ползунков видны рывки старыми значениями) —
        // актуальные настройки сразу уйдут в новый расчёт ниже.
        if f.preview && !f.dirty {
            let path = f.path.clone();
            let keys = self.doc.set_layer_pixels(&path, pixels);
            self.invalidate(keys);
            // показанное с видеокарты «OK» не примет: точный расчёт — следом, в фоне
            self.filter_shown = exact.then_some(gen);
            if !exact {
                let (job, w, h, color, ctx) = (self.filter.clone(), self.doc.width, self.doc.height, self.color(), ctx.clone());
                let Some(job) = job else { return };
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send((filter_result(&job, w, h, color), true));
                    ctx.request_repaint();
                });
                self.filter_job = Some(FilterJob { gen, rx, refine: true });
            }
        }
    }

    /// «Изменить разрешение / размер…»: размер — холста, остальное — как в прошлый раз.
    fn open_canvas_dialog(&mut self, resample: bool) {
        let (keep_ratio, mode, anchor) = self.canvas_last;
        self.canvas_dialog = Some(CanvasDialog { resample, size: [self.doc.width, self.doc.height], keep_ratio, mode, anchor });
    }

    fn finish_filter(&mut self, apply: bool) {
        let Some(f) = self.filter.take() else { return };
        let mut f = f;
        let job = self.filter_job.take();
        let current = !f.dirty && f.preview;
        if apply && current && job.is_none() && self.filter_shown == Some(self.filter_gen) {
            // на слое уже последний предпросмотр — второй раз не считать
        } else {
            let pixels = match job {
                // фоновый счёт последних настроек — дождаться его
                Some(j) if apply && current && j.gen == self.filter_gen => match j.rx.recv() {
                    Ok((p, true)) => p,
                    _ => filter_result(&f, self.doc.width, self.doc.height, self.color()),
                },
                _ if apply => filter_result(&f, self.doc.width, self.doc.height, self.color()),
                _ => (*f.original).clone(),
            };
            let keys = self.doc.set_layer_pixels(&f.path, pixels);
            self.invalidate(keys);
        }
        self.filter_shown = None;
        let original = Arc::try_unwrap(std::mem::take(&mut f.original)).unwrap_or_else(|a| (*a).clone());
        f.sel = Default::default();
        if apply {
            self.rec(actions::Step::Filter(f.kind, actions::filter_params(&f)));
            let sel = self.doc.selection.clone();
            self.doc.move_commit(&f.path, original, None, sel);
            self.dirty = true;
            self.thumbs.clear();
        }
        // настройки — для следующего открытия, и после «Отмены» тоже
        self.filter_last = Some(f);
    }

    /// Градиент с текущими настройками и цветами.
    fn make_gradient(&self, from: [f64; 2], to: [f64; 2]) -> paint_core::filters::Gradient {
        let (f, b) = (self.color(), self.back);
        let o = self.grad_opts;
        paint_core::filters::Gradient {
            from,
            to,
            circle: o.circle,
            fg: [f.r(), f.g(), f.b()],
            bg: (!o.to_transparent).then_some([b.r(), b.g(), b.b()]),
            reverse: o.reverse,
            s_curve: o.s_curve,
        }
    }

    /// Нажатие инструментом «Градиент»: у конца — тянуть его, иначе — новый градиент.
    fn gradient_press(&mut self, c: Vec2) {
        let p = [c.x as f64, c.y as f64];
        let tol = 8.0 / self.zoom as f64;
        if let Some(e) = self.gradient.as_mut() {
            let near = |q: [f64; 2]| (q[0] - p[0]).hypot(q[1] - p[1]) < tol;
            e.drag = Some(if near(e.g.to) {
                1
            } else if near(e.g.from) {
                0
            } else {
                e.g.from = p;
                e.g.to = p;
                e.dirty = true;
                1
            });
            return;
        }
        if !self.can_paint() {
            self.status = String::from(tr("Градиент рисуется на видимом обычном слое без запрета рисования"));
            return;
        }
        let Some(layer) = self.doc.layer(&self.selected) else { return };
        self.gradient = Some(GradientEdit {
            path: self.selected.clone(),
            original: layer.pixels.clone(),
            g: self.make_gradient(p, p),
            drag: Some(1),
            dirty: true,
        });
    }

    /// Слой с градиентом (пока концы совпадают — без градиента).
    fn gradient_result(&self, e: &GradientEdit) -> paint_core::tile::ColorMap {
        if e.g.from == e.g.to {
            return e.original.clone();
        }
        let sel = &self.doc.selection;
        let preserve = self.doc.layer(&e.path).is_some_and(|l| l.preserve_opacity);
        paint_core::filters::gradient(&e.original, self.doc.width, self.doc.height, &e.g, &|x, y| sel.amount(x, y), preserve)
    }

    /// Обновить предпросмотр градиента (настройки и цвета могли поменяться).
    fn update_gradient(&mut self) {
        let Some(e) = self.gradient.as_ref() else { return };
        let g = self.make_gradient(e.g.from, e.g.to);
        let e = self.gradient.as_mut().unwrap();
        if g != e.g {
            e.g = g;
            e.dirty = true;
        }
        if !e.dirty {
            return;
        }
        e.dirty = false;
        let e = self.gradient.as_ref().unwrap();
        let (path, pixels) = (e.path.clone(), self.gradient_result(e));
        let keys = self.doc.set_layer_pixels(&path, pixels);
        self.invalidate(keys);
    }

    fn finish_gradient(&mut self, apply: bool) {
        let Some(e) = self.gradient.take() else { return };
        let apply = apply && e.g.from != e.g.to;
        let pixels = if apply { self.gradient_result(&e) } else { e.original.clone() };
        let keys = self.doc.set_layer_pixels(&e.path, pixels);
        self.invalidate(keys);
        if apply {
            let sel = self.doc.selection.clone();
            self.doc.move_commit(&e.path, e.original, None, sel);
            self.dirty = true;
            self.thumbs.clear();
        }
    }

    /// Закрыть многоугольное лассо и выделить.
    fn close_polygon(&mut self) {
        let Some(d) = self.sel_poly.take() else { return };
        if d.fill {
            self.lasso_fill_points(&d.points);
            return;
        }
        let pts: Vec<[f64; 2]> = d.points.iter().map(|p| [p.x as f64, p.y as f64]).collect();
        let area = paint_core::selection::polygon_aa(&pts, self.lasso_aa);
        self.apply_selection(&area, d.mode);
    }

    /// Сдвиг клавишами, как в SAI 2017 (сверено вживую): Alt+стрелки (Nudge) при выделении
    /// двигают только его рамку, без выделения — слой; Ctrl+стрелки (Cut & Nudge) вырезают
    /// выделенное и двигают вместе с рамкой, без выделения — слой. Shift — шаг 10 px.
    fn nudge(&mut self, dx: i32, dy: i32, cut: bool) {
        if !cut && !self.doc.selection.is_empty() {
            self.doc.nudge_selection(dx, dy);
            self.sel_dirty = true;
            return;
        }
        if !self.doc.layer(&self.selected).is_some_and(|l| l.movable()) {
            return;
        }
        if cut && !self.doc.selection.is_empty() && !self.doc.has_pixels_in_selection(&self.selected) {
            self.status = String::from(tr("В выделении нет рисунка, нечего вырезать"));
            return;
        }
        let keys = self.doc.move_layer_pixels(&self.selected.clone(), dx, dy);
        if !keys.is_empty() {
            self.invalidate(keys);
            self.sel_dirty = true;
            self.thumbs.clear();
            self.dirty = true;
        }
    }

    /// Залить область `area` основным цветом на текущем слое.
    fn fill_area(&mut self, area: &paint_core::tile::MaskMap) {
        if !self.can_paint() {
            self.status = String::from(tr("Заливать можно видимый обычный слой без запрета рисования"));
            return;
        }
        let c = self.color();
        let keys = self.doc.fill(&self.selected.clone(), area, [c.r(), c.g(), c.b()]);
        self.invalidate(keys);
        self.thumbs.clear();
        self.dirty = true;
    }

    /// Заливка «ведром» с точки (x, y).
    /// «Закрыть щели» и «Под линию» у палочки и заливки.
    fn gap_rows(&mut self, ui: &mut egui::Ui, lw: f32, w: f32) {
        for (label, v, max) in [(tr("Закрыть щели"), &mut self.fill_gap, 20u32), (tr("Под линию"), &mut self.fill_expand, 10)] {
            sai_ui::row(ui, label, lw, true, |ui| {
                let mut f = *v as f32;
                let text = if *v == 0 { tr("нет").to_string() } else { format!("{} px", *v) };
                if sai_ui::bar(ui, &mut f, 0.0, max as f32, text, w, true).changed() {
                    *v = f.round().clamp(0.0, max as f32) as u32;
                }
            });
        }
        ui.checkbox(&mut self.fill_omissions, tr("Уменьшить мелкие пропуски")).on_hover_text(tr("У кончиков сужающихся линий и хвостов мазков заливка не оставляет светлых точек"));
    }

    fn fill_at(&mut self, x: f32, y: f32) {
        let src = self.doc.pick_source(&self.selected);
        let area = paint_core::selection::magic_wand_closing(&src, self.doc.width, self.doc.height, x.floor() as i32, y.floor() as i32, paint_core::selection::WandOptions { tolerance: self.wand_tolerance, gap: self.fill_gap, expand: self.fill_expand, omissions: self.fill_omissions });
        self.fill_area(&area);
    }

    /// Alt+Delete: залить выделенное (без выделения — весь слой).
    fn fill_selection(&mut self) {
        self.rec(actions::Step::Fill);
        let all = paint_core::selection::Selection::all(self.doc.width, self.doc.height);
        self.fill_area(&all);
    }

    /// Выделение по непрозрачности слоя (Ctrl + щелчок по миниатюре).
    fn select_by_opacity(&mut self, path: &[usize], mode: Combine) {
        let Some(layer) = self.doc.layer(path) else { return };
        if layer.children.is_some() {
            return;
        }
        let area = paint_core::selection::from_opacity(&layer.pixels);
        self.apply_selection(&area, mode);
    }

    /// Волшебная палочка по текущему слою.
    fn wand_at(&mut self, x: f32, y: f32, mode: Combine) {
        let src = self.doc.pick_source(&self.selected);
        let area = paint_core::selection::magic_wand_closing(&src, self.doc.width, self.doc.height, x.floor() as i32, y.floor() as i32, paint_core::selection::WandOptions { tolerance: self.wand_tolerance, gap: self.fill_gap, expand: self.fill_expand, omissions: self.fill_omissions });
        self.apply_selection(&area, mode);
    }

    /// Инструмент, у которого допуск правится протяжкой: палочка (`true`) или заливка (`false`).
    fn tol_tool(&self) -> Option<bool> {
        if self.tool == Tool::Wand {
            return Some(true);
        }
        if self.tool == Tool::Fill || (self.tool == Tool::Brush && self.kind() == ToolKind::Bucket) {
            return Some(false);
        }
        None
    }

    /// Нажали палочкой или заливкой: запомнить точку и допуск и сразу показать область.
    fn begin_tol_drag(&mut self, wand: bool, anchor: f32, at: Vec2, mode: Combine) {
        if !wand && !self.can_paint() {
            self.status = tr("Заливать можно видимый обычный слой без запрета рисования").to_string();
            return;
        }
        let src = self.doc.pick_source(&self.selected);
        let sel_before = self.doc.selection.clone();
        let tol = self.wand_tolerance;
        self.tol_drag = Some(TolDrag {
            anchor,
            base: tol as f32,
            tol,
            wand,
            at: (at.x, at.y),
            mode,
            path: self.selected.clone(),
            src,
            sel_before,
            area: None,
            shown: None,
            originals: HashMap::new(),
            last: 0.0,
            cost: 0.0,
        });
        self.tol_drag_show(0.0);
    }

    /// Пересчитать и показать область для действующего допуска: палочка — выделением,
    /// заливка — пикселями слоя (в историю пока не пишем).
    fn tol_drag_show(&mut self, now: f64) {
        let started = Instant::now();
        let (wand, mode, sel_before, path, area, mut originals) = {
            let Some(d) = self.tol_drag.as_mut() else { return };
            let area = paint_core::selection::magic_wand_closing(
                &d.src,
                self.doc.width,
                self.doc.height,
                d.at.0.floor() as i32,
                d.at.1.floor() as i32,
                paint_core::selection::WandOptions { tolerance: d.tol, gap: self.fill_gap, expand: self.fill_expand, omissions: self.fill_omissions },
            );
            d.area = Some(area.clone());
            d.shown = Some(d.tol);
            d.last = now;
            (d.wand, d.mode, d.sel_before.clone(), d.path.clone(), area, std::mem::take(&mut d.originals))
        };
        if wand {
            // от выделения на момент нажатия, чтобы уменьшение допуска возвращало прежнее
            let mut next = sel_before;
            next.combine(&area, mode);
            self.doc.selection = next;
            self.sel_dirty = true;
        } else {
            let c = self.color();
            // сначала вернуть плитки, показанные при прошлом допуске: иначе уменьшение допуска
            // не возвращает уже залитые точки — видно только при отпускании
            let back = self.doc.restore_tiles(&path, &originals);
            let keys = self.doc.fill_preview(&path, &area, [c.r(), c.g(), c.b()], true, &mut originals);
            if let Some(d) = self.tol_drag.as_mut() {
                d.originals = originals;
            }
            self.invalidate(back);
            self.invalidate(keys);
        }
        if let Some(d) = self.tol_drag.as_mut() {
            d.cost = started.elapsed().as_secs_f64();
        }
        // Проверка «на лету»: `PAINT_TOL_SHOT` — папка, куда после каждого пересчёта допуска
        // кладётся холст (имя файла — текущий допуск). Так видно, что показ меняется до отпускания.
        if let Some(dir) = std::env::var_os("PAINT_TOL_SHOT") {
            if self.tol_drag.as_ref().is_some_and(|d| !d.wand) {
                let path = std::path::Path::new(&dir).join(format!("tol-{:03}.png", self.wand_tolerance));
                let _ = paint_core::io::save_png(&path, self.doc.width, self.doc.height, &self.doc.flatten());
            }
        }
        self.status = format!("{}: {}", tr("Допуск"), self.wand_tolerance);
    }

    /// Сдвиг при протяжке: влево — меньше, вправо — больше. Первые 6 точек не считаются,
    /// чтобы обычный щелчок не менял допуск. Возвращает `true`, если допуск изменился.
    fn update_tol_drag(&mut self, x: f32) -> bool {
        // 3 точки экрана на единицу допуска: весь диапазон 0..=255 — за 765 точек
        const STEP: f32 = 3.0;
        const DEAD: f32 = 6.0;
        let Some(d) = self.tol_drag.as_mut() else { return false };
        let dx = x - d.anchor;
        let want = if dx.abs() <= DEAD {
            d.base
        } else {
            (d.base + (dx.abs() - DEAD) / STEP * dx.signum()).round()
        };
        let tol = want.clamp(0.0, 255.0) as u8;
        if tol == d.tol {
            return false;
        }
        d.tol = tol;
        self.wand_tolerance = tol;
        true
    }

    /// Пересчитать показ, если допуск сменился, но не чаще ~40 раз в секунду. Возвращает,
    /// через сколько секунд повторить, если пересчёт отложен.
    fn tol_drag_tick(&mut self, now: f64) -> Option<f64> {
        let wait = {
            let Some(d) = self.tol_drag.as_ref() else { return None };
            if d.shown == Some(d.tol) {
                return None;
            }
            // не чаще 40 раз в секунду и не чаще, чем успевает считаться область
            d.last + 0.025f64.max(d.cost) - now
        };
        if wait > 0.0 {
            return Some(wait);
        }
        self.tol_drag_show(now);
        None
    }

    /// Отпустили: у палочки — одно действие с выделением, у заливки — заливка одной записью.
    fn end_tol_drag(&mut self, now: f64) {
        if self.tol_drag.as_ref().is_some_and(|d| d.shown != Some(d.tol)) {
            self.tol_drag_show(now);
        }
        let Some(d) = self.tol_drag.take() else { return };
        let Some(area) = d.area else { return };
        if d.wand {
            // вернуть выделение до нажатия: отмена шага вернёт именно его
            self.doc.selection = d.sel_before;
            self.sel_dirty = true;
            self.apply_selection(&area, d.mode);
        } else {
            let keys = self.doc.restore_tiles(&d.path, &d.originals);
            self.invalidate(keys);
            let c = self.color();
            let keys = self.doc.fill(&d.path, &area, [c.r(), c.g(), c.b()]);
            self.invalidate(keys);
            self.thumbs.clear();
            self.dirty = true;
            self.status = format!("{}: {}", tr("Допуск"), self.wand_tolerance);
        }
    }

    /// Прервать показ без правки (смена инструмента, потеря мыши): вернуть пиксели и выделение.
    fn cancel_tol_drag(&mut self) {
        let Some(d) = self.tol_drag.take() else { return };
        if d.wand {
            self.doc.selection = d.sel_before;
            self.sel_dirty = true;
        } else {
            let keys = self.doc.restore_tiles(&d.path, &d.originals);
            self.invalidate(keys);
        }
    }

    /// Пипетка фильтра «Заменить цвет»: берём видимый цвет холста и сразу выходим из режима.
    fn filter_pick_source_at(&mut self, x: f32, y: f32) -> bool {
        let Some(f) = self.filter.as_ref() else { return false };
        if f.kind != FilterKind::ReplaceColor || !f.pick_source {
            return false;
        }
        let key = ((x as i32).div_euclid(TILE), (y as i32).div_euclid(TILE));
        let rgba = self.doc.render_tile(key);
        let i = (((y as i32).rem_euclid(TILE) * TILE + (x as i32).rem_euclid(TILE)) * 4) as usize;
        let rgb = [rgba[i], rgba[i + 1], rgba[i + 2]];
        if let Some(f) = self.filter.as_mut() {
            f.replace.source = rgb;
            f.pick_source = false;
            f.dirty = true;
        }
        self.status = format!("{}: #{:02X}{:02X}{:02X}", tr("Исходный цвет"), rgb[0], rgb[1], rgb[2]);
        true
    }

    fn pick_color(&mut self, x: f32, y: f32) {
        // пиксельное перо с пипеткой «Layer ARGB»: цвет и прозрачность точки текущего слоя
        let argb = self.tool == Tool::Brush && self.brushes.get(self.brush).is_some_and(|b| b.kind == ToolKind::PixelPen && b.argb_pick);
        if argb {
            if let Some(l) = self.doc.layer(&self.selected) {
                let [r, g, b, a] = paint_core::pixel::to_rgba8(l.pixels.get(x.floor() as i32, y.floor() as i32));
                let p = &mut self.brushes[self.brush].params;
                p.erase = a == 0;
                if a > 0 {
                    p.density = a as f32 / 255.0;
                    self.hsv = sai_ui::rgb_to_hsv(Color32::from_rgb(r, g, b));
                }
                self.status = if a == 0 { tr("Пипетка ARGB: прозрачная точка — перо стирает").to_string() } else { trf("Пипетка ARGB: непрозрачность {0}", &[&a]) };
            }
            return;
        }
        if self.pick_layer {
            // только текущий слой: прозрачное не берётся
            if let Some(l) = self.doc.layer(&self.selected) {
                let [r, g, b, a] = paint_core::pixel::to_rgba8(l.pixels.get(x.floor() as i32, y.floor() as i32));
                if a > 0 {
                    self.hsv = sai_ui::rgb_to_hsv(Color32::from_rgb(r, g, b));
                }
            }
            return;
        }
        // текущий и нижние слои без коррекций, фона и холстовой текстуры; прозрачное не берётся
        if let Some([r, g, b, a]) = self.doc.sample_current_and_below_unadjusted(&self.selected, x.floor() as i32, y.floor() as i32) {
            if a > 0 {
                self.hsv = sai_ui::rgb_to_hsv(Color32::from_rgb(r, g, b));
            }
        }
    }

    /// Новый слой контура над текущим: рисовать пером — получаются кривые, как в SAI.
    fn add_linework_layer(&mut self) {
        self.rec(actions::Step::NewLayer(2));
        let mut path = self.selected.clone();
        let index = path.pop().map_or(0, |i| i + 1);
        let n = count_layers(&self.doc.layers) + 1;
        let mut layer = Layer::new(&trf("Контур{0}", &[&n]));
        layer.vector = Some(paint_formats::linework::empty());
        path.push(index);
        let keys = self.doc.insert_layer(&path, layer);
        self.selected = path;
        self.after_structure(keys);
    }

    fn add_layer(&mut self, folder: bool) {
        self.rec(actions::Step::NewLayer(folder as u8));
        let mut path = self.selected.clone();
        let index = path.pop().map_or(0, |i| i + 1);
        let n = count_layers(&self.doc.layers) + 1;
        let new = if folder { Layer::folder(&trf("Папка{0}", &[&n]), Vec::new()) } else { Layer::new(&trf("Слой{0}", &[&n])) };
        path.push(index);
        let keys = self.doc.insert_layer(&path, new);
        self.selected = path;
        self.after_structure(keys);
    }

    /// Действия со слоем из кнопок под списком, меню «Слой» и клавиш образца.
    /// Маска выбранного слоя: 0 — новая, 1 — применить, 2 — удалить.
    fn mask_command(&mut self, what: u8) {
        if self.filter.is_some() {
            self.finish_filter(true);
        }
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        let path = self.selected.clone();
        let keys = match what {
            0 => self.doc.new_mask(&path),
            1 => self.doc.apply_mask(&path),
            _ => self.doc.set_mask(&path, None),
        };
        // после новой маски кисть сразу рисует в ней
        self.mask_edit = what == 0 && self.doc.layer(&path).is_some_and(|l| l.mask.is_some());
        self.invalidate(keys);
        self.thumbs.clear();
        self.dirty = true;
    }

    fn layer_action(&mut self, action: LayerAction) {
        self.rec(actions::Step::Layer(action));
        if self.filter.is_some() {
            self.finish_filter(true);
        }
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        let path = self.selected.clone();
        let result = match action {
            LayerAction::Duplicate => {
                let keys = self.doc.duplicate_layer(&path);
                let mut p = path.clone();
                *p.last_mut().unwrap_or(&mut 0) += 1;
                Some((p, keys))
            }
            LayerAction::Delete => {
                let keys = self.doc.delete_layer(&path);
                Some((path.clone(), keys))
            }
            LayerAction::Clear => {
                let keys = self.doc.clear_layer(&path);
                self.willow_drop_session();
                Some((path.clone(), keys))
            }
            LayerAction::Merge => self.doc.merge_down(&path),
            LayerAction::Transfer => self.doc.transfer_down(&path).map(|(_, k)| (path.clone(), k)),
            LayerAction::Up => self.doc.move_layer(&path, 1),
            LayerAction::Down => self.doc.move_layer(&path, -1),
        };
        match result {
            Some((p, keys)) => {
                self.selected = p;
                self.after_structure(keys);
            }
            None => self.status = String::from(tr("С этим слоем так нельзя (нужен обычный слой и обычный слой под ним)")),
        }
    }

    /// То же, но без пометки «изменено» (живая правка, которая потом запишется шагом).
    fn after_structure_quiet(&mut self, keys: Vec<Key>) {
        let dirty = self.dirty;
        self.after_structure(keys);
        self.dirty = dirty;
    }

    /// После изменения стопки: проверить выбор, перерисовать, обновить миниатюры.
    fn after_structure(&mut self, keys: Vec<Key>) {
        self.dirty = true;
        if self.doc.layer(&self.selected).is_none() {
            let mut p = self.selected.clone();
            while let Some(last) = p.last_mut() {
                if *last > 0 {
                    *last -= 1;
                    if self.doc.layer(&p).is_some() {
                        break;
                    }
                } else {
                    p.pop();
                    if self.doc.layer(&p).is_some() {
                        break;
                    }
                }
            }
            self.selected = if self.doc.layer(&p).is_some() { p } else { first_raster(&self.doc.layers).unwrap_or_default() };
        }
        self.thumbs.clear();
        self.invalidate(keys);
    }

    /// Масштаб вокруг центра области просмотра.
    /// Повернуть вид на `step` градусов (0 — сбросить угол). Рисунок не меняется.
    /// «Сбросить положение вида» (Home в SAI): холст посередине окна, масштаб прежний.
    fn reset_view_position(&mut self) {
        let r = self.view;
        if r.width() > 0.0 {
            let (w, h) = (self.doc.width as f32, self.doc.height as f32);
            self.offset = Vec2::new((w - r.width() / self.zoom) / 2.0, (h - r.height() / self.zoom) / 2.0);
        }
    }

    fn rotate_view(&mut self, step: f32) {
        if step == 0.0 {
            self.view_angle = 0.0;
        } else {
            let mut d = self.view_angle.to_degrees() + step;
            while d > 180.0 {
                d -= 360.0;
            }
            while d <= -180.0 {
                d += 360.0;
            }
            self.view_angle = d.to_radians();
        }
    }

    /// Масштаб «по окну»: холст целиком в области просмотра (с полем 5 %). Маленькие холсты
    /// тоже увеличиваются — до заполнения окна, в пределах общего предела масштаба.
    /// `None`, пока область просмотра не размечена.
    fn fit_zoom(&self) -> Option<f32> {
        let r = self.view;
        if r.width() <= 10.0 || r.height() <= 10.0 {
            return None;
        }
        let (w, h) = (self.doc.width as f32, self.doc.height as f32);
        Some(((r.width() / w).min(r.height() / h) * 0.95).clamp(0.02, 32.0))
    }

    /// Сейчас показан масштаб «по окну» — по этому признаку кнопка в строке состояния
    /// решает, что включить следующим щелчком.
    fn zoom_is_fit(&self) -> bool {
        self.fit_zoom().is_some_and(|f| (self.zoom - f).abs() <= f * 0.002)
    }

    /// Кнопка ■ в строке состояния: переключает «по окну» ↔ «100 %».
    fn toggle_zoom_fit(&mut self) {
        if self.zoom_is_fit() {
            self.set_zoom(1.0 / self.ppp);
        } else {
            self.fit_pending = true;
        }
    }

    fn set_zoom(&mut self, zoom: f32) {
        let zoom = zoom.clamp(0.02, 32.0);
        if self.view.is_positive() {
            let c = self.view.size() / 2.0;
            let anchor = c / self.zoom + self.offset;
            self.offset = anchor - c / zoom;
        }
        self.zoom = zoom;
    }

    /// Сменить угол вида вокруг центра области просмотра (`rect.center()`), не двигая offset:
    /// точка документа под центром экрана остаётся на месте, холст не «уезжает».
    fn set_view_angle_about_center(&mut self, _rect: Rect, angle: f32) {
        self.view_angle = angle;
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::menu::bar(ui, |ui| {
            ui.menu_button(menu_title(keys::hint(tr("Файл(F)"))), |ui| {
                if ui.add(menu_icons::button("Создать холст…")).clicked() {
                    // Берём текстуру с текущего холста: выбор в окне — это та же
                    // «画布纹理», что и в свойствах слоя.
                    self.new_paper = self
                        .doc
                        .layers
                        .first()
                        .and_then(|l| l.paper.as_ref())
                        .map_or_else(String::new, |p| p.name.clone());
                    self.show_new = true;
                    ui.close_menu();
                }
                if ui.add(menu_item("Открыть…", "Ctrl+O")).clicked() {
                    self.ask_open();
                    ui.close_menu();
                }
                if ui.add(menu_item("Сохранить", "Ctrl+S")).clicked() {
                    self.save();
                    ui.close_menu();
                }
                if ui.add(menu_item("Сохранить как…", "Shift+Ctrl+S")).clicked() {
                    self.ask_save_as();
                    ui.close_menu();
                }
                if ui.add(menu_item("Закрыть", "Ctrl+W")).clicked() {
                    self.request_close_view(self.active_view);
                    ui.close_menu();
                }
                if ui.add(menu_item("Сохранить с номером", "")).clicked() {
                    self.save_numbered();
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Сохранить набор кистей…")).on_hover_text(tr("Все инструменты сетки — одним файлом .gsbrushes")).clicked() {
                    self.ask_save_brush(None);
                    ui.close_menu();
                }
                self.recording_menu(ui);
                if ui.add(menu_icons::button("Водяной знак…")).clicked() {
                    self.show_watermark = true;
                    self.watermark_preview = None;
                    ui.close_menu();
                }
                ui.separator();
                if ui.checkbox(&mut self.always_viewer, tr("Всегда использовать обозреватель файлов")).changed() {
                    self.save_settings();
                }
                if ui.add(menu_icons::button("Открыть через обозреватель…")).clicked() {
                    self.open_viewer(file_viewer::Mode::Open);
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Сохранить через обозреватель…")).clicked() {
                    self.open_viewer(file_viewer::Mode::Save);
                    ui.close_menu();
                }
                ui.separator();
                ui.menu_button(menu_icons::label("Экспорт"), |ui| {
                    for (label, ext) in EXPORTS {
                        if ext == "psd" {
                            ui.separator();
                        }
                        if ui.add(menu_icons::button(label)).clicked() {
                            self.export_as(ext);
                            ui.close_menu();
                        }
                    }
                });
                let mut pick = None;
                let mut clear_recent = false;
                ui.add_enabled_ui(!self.recent.is_empty(), |ui| {
                    ui.menu_button(menu_icons::label("Недавние"), |ui| {
                        for p in &self.recent {
                            let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                            if ui.add(egui::Button::new(menu_icons::with_icon(Some(egui_phosphor::regular::FILE_IMAGE), &name))).on_hover_text(p.display().to_string()).clicked() {
                                pick = Some(p.clone());
                                ui.close_menu();
                            }
                        }
                        ui.separator();
                        if ui.add(menu_icons::button("Очистить список")).clicked() {
                            clear_recent = true;
                            ui.close_menu();
                        }
                    });
                });
                if clear_recent {
                    self.recent.clear();
                    self.save_settings();
                }
                if let Some(p) = pick {
                    if p.exists() {
                        self.open(p);
                    } else {
                        self.status = trf("Файла больше нет: {0}", &[&p.display()]);
                        self.recent.retain(|r| *r != p);
                    }
                }
                ui.separator();
                if ui.add(menu_item("Холст из буфера обмена", "Ctrl+B")).clicked() {
                    self.canvas_from_clipboard();
                    ui.close_menu();
                }
                ui.separator();
                if ui.add(menu_icons::button("Выход")).clicked() {
                    self.quit_requested = true;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button(menu_title(keys::hint(tr("Правка(E)"))), |ui| {
                if ui
                    .add_enabled(
                        self.doc.can_undo(),
                        menu_item("Отменить", "Ctrl+Z"),
                    )
                    .clicked()
                {
                    self.undo();
                    ui.close_menu();
                }
                if ui
                    .add_enabled(
                        self.doc.can_redo(),
                        menu_item("Повторить", "Ctrl+Y"),
                    )
                    .clicked()
                {
                    self.redo();
                    ui.close_menu();
                }
                ui.separator();
                if ui.add(menu_item("Вырезать", "Ctrl+X")).clicked() {
                    self.copy(true, false);
                    ui.close_menu();
                }
                if ui.add(menu_item("Копировать", "Ctrl+C")).clicked() {
                    self.copy(false, false);
                    ui.close_menu();
                }
                if ui.add(menu_item("Вставить", "Ctrl+V")).clicked() {
                    self.paste();
                    ui.close_menu();
                }
                if ui.add_enabled(!self.doc.selection.is_empty(), menu_icons::button("Копировать по границам выделения")).clicked() {
                    self.copy(false, true);
                    ui.close_menu();
                }
            });
            ui.menu_button(menu_title(keys::hint(tr("Холст(C)"))), |ui| {
                for (item, resample) in [("Изменить разрешение…", true), ("Изменить размер…", false)] {
                    if ui.add(menu_icons::button(item)).clicked() {
                        self.open_canvas_dialog(resample);
                        ui.close_menu();
                    }
                }
                if ui.add(menu_icons::button("Перевести в оттенки серого…")).clicked() {
                    self.ask_gray = true;
                    ui.close_menu();
                }
                ui.separator();
                for (item, op) in [
                    ("Отразить по горизонтали", 0),
                    ("Отразить по вертикали", 1),
                    ("Повернуть на 90° против часовой", 2),
                    ("Повернуть на 90° по часовой", 3),
                ] {
                    if ui.add(menu_icons::button(item)).clicked() {
                        self.rec(actions::Step::Canvas(op));
                        self.canvas_op(|d| match op {
                            0 => d.flip_canvas(true),
                            1 => d.flip_canvas(false),
                            2 => d.rotate_canvas(false),
                            _ => d.rotate_canvas(true),
                        });
                        ui.close_menu();
                    }
                }
                if ui.add_enabled(!self.doc.selection.is_empty(), menu_icons::button("Обрезать по выделению")).clicked() {
                    self.rec(actions::Step::Trim);
                    self.canvas_op(|d| d.trim_to_selection());
                    self.sel_dirty = true;
                    ui.close_menu();
                }
                ui.separator();
                ui.menu_button(menu_icons::label("Фон холста"), |ui| {
                    if ui.add(menu_icons::button("Цвет фона холста…")).clicked() {
                        self.bg_color_edit = Some(self.doc.bg_color);
                        ui.close_menu();
                    }
                    ui.separator();
                    // как в SAI 2017: код фона — байт 0x11 заголовка .sai2
                    for (code, name) in [
                        (0x40, "Прозрачный (цвет)"),
                        (0x30, "Прозрачный (чёрный)"),
                        (0x20, "Прозрачный (белый)"),
                        (0x10, "Прозрачный (тёмная шашка)"),
                        (0x00, "Прозрачный (светлая шашка)"),
                        (0x21, "Цвет"),
                        (0x11, "Чёрный"),
                        (0x01, "Белый"),
                    ] {
                        if ui.radio(self.doc.bg_code == code, tr(name)).clicked() {
                            let color = self.doc.bg_color;
                            self.doc.set_background(code, color);
                            self.invalidate_all();
                            self.dirty = true;
                            ui.close_menu();
                        }
                    }
                });
                // как в SAI 2017: цвет каймы и бумаги у эффектов слоя (метка в заголовке .sai2)
                ui.menu_button(menu_icons::label(tr("Цвет эффектов слоя")), |ui| {
                    for (fx, name) in [
                        (4u8, "Как в версии 1"),
                        (3, "Умножение"),
                        (2, "Глубокий"),
                        (1, "Яркий"),
                        (0, "Обычный"),
                    ] {
                        if ui.radio(self.doc.fx() == fx, tr(name)).clicked() {
                            self.doc.effect_color = paint_core::paper::fx_tag(fx);
                            self.invalidate_all();
                            self.dirty = true;
                            ui.close_menu();
                        }
                    }
                });
            });
            ui.menu_button(menu_title(keys::hint(tr("Слой(L)"))), |ui| {
                if ui.add(menu_icons::button("Новый слой")).clicked() {
                    self.add_layer(false);
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Новый слой контура")).clicked() {
                    self.add_linework_layer();
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Новый слой фигур")).clicked() {
                    self.add_shape_layer();
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Новая папка")).clicked() {
                    self.add_layer(true);
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Новый слой 3D…")).on_hover_text(tr("Модель glTF (.glb, .gltf, .vrm), OBJ, FBX, PMX или COLLADA: камера, поза по суставам, вид")).clicked() {
                    let dir = self.file.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("x"));
                    if !self.native_dialog(files::Ask::Model3d(false), &dir) {
                        self.status = String::from(tr("Окно выбора файла недоступно; перетащите файл модели в окно"));
                    }
                    ui.close_menu();
                }
                if ui.add_enabled(self.s3d.is_some(), menu_icons::button("Окно 3D")).clicked() {
                    self.show_3d = true;
                    ui.close_menu();
                }
                ui.menu_button(menu_icons::label("Новый слой коррекции"), |ui| {
                    for a in layer_style::kinds() {
                        let name = layer_style::adjust_name(&a);
                        let clicked = if layer_style::sssp_only(&a) {
                            ui.add(egui::Button::new(menu_icons::badge(name, "sssp"))).clicked()
                        } else {
                            ui.button(name).clicked()
                        };
                        if clicked {
                            self.add_adjust_layer(a);
                            ui.close_menu();
                        }
                    }
                });
                if ui.add(menu_icons::button("Марионетка (Puppet)…")).clicked() {
                    self.puppet.show = true;
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Стиль и коррекция слоя…")).clicked() {
                    self.show_style = true;
                    ui.close_menu();
                }
                ui.separator();
                for (item, key, action) in [
                    ("Копировать слой", "", LayerAction::Duplicate),
                    ("Удалить слой", "", LayerAction::Delete),
                    ("Очистить слой", "Delete", LayerAction::Clear),
                    ("Перенести на нижний", "F", LayerAction::Transfer),
                    ("Слить с нижним", "Ctrl+E", LayerAction::Merge),
                    ("Поднять слой", "Ctrl+[", LayerAction::Up),
                    ("Опустить слой", "Ctrl+]", LayerAction::Down),
                ] {
                    if ui.add(menu_item(item, key)).clicked() {
                        self.layer_action(action);
                        ui.close_menu();
                    }
                }
                if ui.add(menu_icons::button("Слой на передний план")).clicked() {
                    self.layer_to_end(true);
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Слой на задний план")).clicked() {
                    self.layer_to_end(false);
                    ui.close_menu();
                }
                let mut alone = self.solo.is_some();
                if ui.checkbox(&mut alone, tr("Показать только этот слой")).clicked() {
                    self.show_alone();
                    ui.close_menu();
                }
                ui.separator();
                for (item, cw) in [("Повернуть слой на 90° против часовой", false), ("Повернуть слой на 90° по часовой", true)] {
                    if ui.add(menu_icons::button(item)).clicked() {
                        self.layer_turn(Some(cw), None);
                        ui.close_menu();
                    }
                }
                for (item, horizontal) in [("Отразить слой по горизонтали", true), ("Отразить слой по вертикали", false)] {
                    if ui.add(menu_icons::button(item)).clicked() {
                        self.layer_turn(None, Some(horizontal));
                        ui.close_menu();
                    }
                }
                ui.separator();
                let masked = self.doc.layer(&self.selected).is_some_and(|l| l.mask.is_some());
                let raster = self.doc.layer(&self.selected).is_some_and(|l| l.children.is_none());
                if ui.add_enabled(!masked, menu_icons::button("Новая маска слоя")).clicked() {
                    self.mask_command(0);
                    ui.close_menu();
                }
                if ui.add_enabled(masked && raster, menu_icons::button("Применить маску")).clicked() {
                    self.mask_command(1);
                    ui.close_menu();
                }
                if ui.add_enabled(masked, menu_icons::button("Удалить маску")).clicked() {
                    self.mask_command(2);
                    ui.close_menu();
                }
                ui.separator();
                if ui.add_enabled(raster, menu_icons::button("Раскрасить по контуру")).on_hover_text(tr("Цветные пятна текущего слоя растекаются до линий остальных видимых слоёв; результат — новый слой под текущим")).clicked() {
                    self.colorize_by_lines();
                    ui.close_menu();
                }
                ui.separator();
                let is_vec = self.doc.layer(&self.selected).is_some_and(|l| l.vector.is_some() || l.scene3d.is_some());
                if ui.add_enabled(is_vec, menu_icons::button("Растеризовать слой")).clicked() {
                    self.s3d_finish();
                    let path = self.selected.clone();
                    let keys = self.doc.rasterize_layer(&path);
                    self.invalidate(keys);
                    self.thumbs.clear();
                    self.dirty = true;
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Яркость в прозрачность")).clicked() {
                    let keys = self.doc.luminance_to_alpha(&self.selected.clone());
                    self.invalidate(keys);
                    self.thumbs.clear();
                }
            });
            ui.menu_button(menu_title(keys::hint(tr("Фильтр(T)"))), |ui| {
                for (item, key, kind) in [("Тон и насыщенность…", "Ctrl+U", FilterKind::HueSaturation), ("Яркость и контраст…", "", FilterKind::BrightnessContrast), ("Уровни…", "", FilterKind::Levels), ("Кривые…", "", FilterKind::Curves), ("Заменить цвет…", "", FilterKind::ReplaceColor)] {
                    if ui.add(menu_item(item, key)).clicked() {
                        self.open_filter(kind);
                        ui.close_menu();
                    }
                }
                // подменю — как в Clip Studio Paint
                ui.menu_button(menu_icons::label("Размытие"), |ui| {
                    for (item, kind) in [
                        ("Среднее", FilterKind::Average),
                        ("Размытие", FilterKind::Blur),
                        ("Сильное размытие", FilterKind::BlurStrong),
                        ("Размытие по Гауссу…", FilterKind::GaussianBlur),
                        ("Размытие линзы…", FilterKind::Lens),
                        ("Размытие в движении…", FilterKind::Motion),
                        ("Радиальное размытие…", FilterKind::Radial),
                        ("Размытие вращением…", FilterKind::Spin),
                        ("Сглаживание краёв", FilterKind::Smoothing),
                    ] {
                        if ui.add(menu_icons::button(item)).clicked() {
                            self.open_filter(kind);
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button(menu_icons::label("Эффекты"), |ui| {
                    for (item, kind) in [
                        ("Дисперсия…", FilterKind::Aberration),
                        ("Шум…", FilterKind::Noise),
                        ("Мозаика…", FilterKind::Mosaic),
                        ("Кристаллизация…", FilterKind::Crystallize),
                        ("Ретро-плёнка…", FilterKind::RetroFilm),
                        ("Карандашный рисунок…", FilterKind::Pencil),
                        ("Художественный…", FilterKind::Artistic),
                    ] {
                        if ui.add(menu_icons::button(item)).clicked() {
                            self.open_filter(kind);
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button(menu_icons::label("Искажение"), |ui| {
                    use paint_core::filters::DistortKind as D;
                    for (item, kind) in [
                        ("Щипок…", D::Pinch),
                        ("Рябь…", D::Ripple),
                        ("Рыбий глаз…", D::Fisheye),
                        ("Полярные координаты…", D::Polar),
                        ("Волна…", D::Wave),
                        ("Скручивание…", D::Twirl),
                    ] {
                        if ui.add(menu_icons::button(item)).clicked() {
                            self.open_filter(FilterKind::Distort(kind));
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button(menu_icons::label("Отрисовка"), |ui| {
                    if ui.add(menu_icons::button("Шум Перлина…")).clicked() {
                        self.open_filter(FilterKind::Perlin);
                        ui.close_menu();
                    }
                });
                ui.menu_button(menu_icons::label("Коррекция"), |ui| {
                    for (item, kind) in [("Удаление пыли…", FilterKind::Dust), ("Изменение толщины линий…", FilterKind::LineWidth), ("Медиана…", FilterKind::Median)] {
                        if ui.add(menu_icons::button(item)).clicked() {
                            self.open_filter(kind);
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button(menu_icons::label("Резкость"), |ui| {
                    for (item, kind) in [("Резкость", FilterKind::Sharpen), ("Сильная резкость", FilterKind::SharpenMore), ("Нерезкая маска…", FilterKind::Unsharp)] {
                        if ui.add(menu_icons::button(item)).clicked() {
                            self.open_filter(kind);
                            ui.close_menu();
                        }
                    }
                });
            });
            ui.menu_button(menu_title(keys::hint(tr("Окно(W)"))), |ui| {
                ui.menu_button(menu_icons::label("Вид"), |ui| {
                    self.view_menu(ui);
                });
                ui.separator();
                let has_lib = self.lib.as_ref().is_some_and(|l| !l.entries.is_empty());
                if ui.add_enabled(has_lib, egui::Button::image_and_text(icons::image(ui.ctx(), "brush"), tr("Библиотека кистей…"))).on_disabled_hover_text(tr("Библиотека пуста: перетащите в окно файлы кистей (.sut, .kpp, .bundle, .abr, .gbr, .gih, .gsbrush) или папку с ними")).clicked() {
                    self.lib_win.open = true;
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Автодействия…")).clicked() {
                    self.show_actions = true;
                    ui.close_menu();
                }
                // Кнопка «Плагины» убрана из правого верхнего угла — вход остаётся здесь.
                ui.menu_button(menu_icons::label("Плагины"), |ui| self.plugins_menu(ui));
                if ui.add(menu_icons::button("Поиск команд…")).clicked() {
                    self.custom.palette = Some((String::new(), 0, false));
                    ui.close_menu();
                }
                if ui.checkbox(&mut self.custom.show_quick, tr("Быстрый доступ")).changed() {
                    self.save_settings();
                    ui.close_menu();
                }
                self.workspace_menu(ui);
                if ui.add(menu_icons::button("Менеджер ресурсов…")).clicked() {
                    self.assets = Some(AssetsWindow::default());
                    ui.close_menu();
                }
                ui.menu_button(menu_icons::label("Показать"), |ui| {
                    for (i, name) in SHOW_NAMES.iter().enumerate() {
                        let mut on = self.win.show[i];
                        if ui.checkbox(&mut on, tr(name)).changed() {
                            self.set_panel_show(i, on);
                        }
                    }
                });
                // как Separate User Interface Panel в SAI: панель — в своём окне
                ui.menu_button(menu_icons::label("Отдельные панели"), |ui| {
                    for i in [3, 2, 1, 0] {
                        let mut on = self.win.separate[i];
                        if ui.checkbox(&mut on, tr(SHOW_NAMES[i])).changed() {
                            self.set_panel_separate(i, on);
                        }
                    }
                });
                ui.menu_button(menu_icons::label("Язык (Language)"), |ui| {
                    for (code, native, _) in i18n::LANGS {
                        if ui.radio(i18n::code() == code, native).clicked() {
                            self.set_language(code, ui.ctx());
                            ui.close_menu();
                        }
                    }
                });
                ui.separator();
                let mut on = keys::hints();
                if ui
                    .checkbox(&mut on, tr("Показывать быстрые клавиши"))
                    .on_hover_text(tr("Клавиши в пунктах меню и во всплывающих подсказках"))
                    .changed()
                {
                    self.set_key_hints(on);
                }
                ui.separator();
                if ui.checkbox(&mut self.show_history, tr("История")).clicked() {
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Опорная картинка…")).on_hover_text(tr("Или перетащите картинку в окно с Ctrl")).clicked() {
                    let dir = self.file.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("x"));
                    if !self.native_dialog(files::Ask::Reference, &dir) {
                        self.status = String::from(tr("Перетащите картинку в окно с Ctrl"));
                    }
                    ui.close_menu();
                }
                let mut dark = self.dark_theme;
                if ui.checkbox(&mut dark, tr("Тёмная тема")).changed() {
                    self.set_dark_theme(dark, ui.ctx());
                }
                // как меню Window в SAI 2017
                let w = &mut self.win;
                ui.menu_button(menu_icons::label("Масштаб интерфейса"), |ui| {
                    for z in [1.0_f32, 1.25, 1.5, 2.0] {
                        if ui.radio((w.ui_scale - z).abs() < 0.01, format!("{:.0}%", z * 100.0)).clicked() {
                            w.ui_scale = z;
                            ui.close_menu();
                        }
                    }
                });
                if ui.add(menu_icons::button("Быстрые клавиши…")).clicked() {
                    self.show_keys = true;
                    ui.close_menu();
                }
                ui.menu_button(menu_icons::label("Режим ползунков HSV"), |ui| {
                    for (m, name) in [(2u8, "HSV"), (1, "HSL"), (0, "V-HSV")] {
                        if ui.radio(w.hsv_mode == m, tr(name)).clicked() {
                            w.hsv_mode = m;
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button(menu_icons::label("Размер образцов"), |ui| {
                    for (m, name) in [(0u8, "Маленький"), (1, "Средний"), (2, "Большой")] {
                        if ui.radio(w.swatch_size == m, tr(name)).clicked() {
                            w.swatch_size = m;
                            ui.close_menu();
                        }
                    }
                });
                let sides = ui.checkbox(&mut w.tools_right, tr("Панель цвета и инструментов справа")).changed() | ui.checkbox(&mut w.layers_right, tr("Панель навигатора и слоёв справа")).changed();
                // у стыкуемых панелей сторона — в дереве вкладок: собрать его заново
                if sides && w.dock {
                    self.dock = dock::default_layout(w.tools_right, w.layers_right);
                }
                ui.checkbox(&mut w.dock, tr("Стыкуемые панели")).on_hover_text(tr("Панель можно схватить за вкладку, оторвать в окно и пристыковать к любому краю"));
                if w.dock && ui.button(tr("Сбросить раскладку панелей")).clicked() {
                    self.dock = dock::default_layout(w.tools_right, w.layers_right);
                    ui.close_menu();
                }
                ui.separator();
                if ui.add(egui::Checkbox::new(&mut w.fullscreen, tr("Полный экран"))).on_hover_text("F11, Shift+Tab").changed() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(w.fullscreen));
                }
                let mut shown = !w.panels_hidden;
                if ui.checkbox(&mut shown, tr("Показывать все панели")).on_hover_text("Tab").changed() {
                    w.panels_hidden = !shown;
                }
                ui.checkbox(&mut w.dot_cursor, tr("Курсор-точка у кистей"));
                ui.checkbox(&mut w.brush_circle, tr("Кружок размера кисти"));
                ui.checkbox(&mut w.size_numbers, tr("Список размеров — только числа"));
                ui.checkbox(&mut w.size_list_bottom, tr("Список размеров — под настройками кисти"));
            });
            ui.menu_button(menu_title(keys::hint(tr("Помощь(H)"))), |ui| {
                if ui.add(menu_icons::button("Клавиши…")).clicked() {
                    self.show_keys = true;
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Настройки…")).clicked() {
                    self.opts_edit = Some(self.opts);
                    ui.close_menu();
                }
                ui.separator();
                if ui.add(menu_icons::button("GrazySAI на GitHub")).clicked() {
                    update::open_url(update::REPO);
                    ui.close_menu();
                }
                if ui.add(menu_icons::button("Проверить обновления…")).clicked() {
                    update::check(&self.update, ui.ctx());
                    self.show_update = true;
                    ui.close_menu();
                }
                if ui.checkbox(&mut self.check_updates, tr("Проверять обновления при запуске")).changed() {
                    let mut s = settings::Settings::load();
                    s.set("check_updates", self.check_updates as u8);
                    s.save();
                }
                ui.separator();
                if ui.add(menu_icons::button("О программе")).clicked() {
                    self.show_about = true;
                    ui.close_menu();
                }
            });
            self.top_right_tools(ui);
        });
    }

    /// Правая часть верхней полосы: зеркало вида, показ масштаба и уведомление об обновлении.
    /// На Windows она рисуется в конце egui-меню (`menu_bar`); на macOS те же элементы
    /// живут в родной строке заголовка окна (см. `mac_menu::ensure_titlebar`).
    fn top_right_tools(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            use egui_phosphor::regular as ph;
            let icon_font = egui::FontId::proportional(16.0);
            // зеркало вида — самая правая кнопка, как просили
            let flip_on = self.view_flip;
            let mut flip = egui::Button::new(egui::RichText::new(ph::FLIP_HORIZONTAL).font(icon_font.clone()))
                .min_size(egui::vec2(24.0, 20.0))
                .frame(flip_on);
            if flip_on {
                flip = flip.fill(ui.visuals().selection.bg_fill);
            }
            if ui.add(flip).on_hover_text(tr("Зеркало вида (H)")).clicked() {
                self.view_flip = !self.view_flip;
            }
            // Всё, что было левее зеркала (GitHub, фильтры, плагины), убрано;
            // показ масштаба перенесён сюда из нижней строки — сразу слева от зеркала.
            self.zoom_widgets_rtl(ui);
            // ненавязчиво: одна строка справа в меню, по щелчку — окно обновления
            let state = self.update.lock().unwrap().clone();
            let notice = match &state {
                update::State::Available(r) => Some(trf("Вышла версия {0}", &[&r.version])),
                update::State::Downloading(_) => Some(tr("Загрузка обновления…").to_string()),
                update::State::Installed(r) => Some(trf("Версия {0} готова — перезапустите", &[&r.version])),
                _ => None,
            };
            if let Some(text) = notice {
                ui.separator();
                let text = egui::RichText::new(format!("⬆ {text}")).color(sai_ui::header());
                if ui.add(egui::Button::new(text).frame(false)).clicked() {
                    self.show_update = true;
                }
            }
        });
    }

    /// Показ масштаба (显示比例) для правого верхнего угла: раскладка справа налево,
    /// поэтому элементы добавляются в обратном порядке — слева направо получается
    /// [масштаб ▼] [−] [+] [по окну / 100%].
    fn zoom_widgets_rtl(&mut self, ui: &mut egui::Ui) {
        let b = Vec2::splat(20.0);
        // Кнопка-переключатель: значок показывает, куда приведёт щелчок, — «по окну»
        // (четыре стрелки) или «100 %» (квадрат сброса масштаба).
        let at_fit = self.zoom_is_fit();
        let (glyph, tip) = if at_fit {
            ("reset", tr("Масштаб 100%").to_string())
        } else {
            ("fit", format!("{} / 100%", tr("По окну")))
        };
        if sai_ui::quick_button(ui, b, false, true, false, &tip, |p, r, c| {
            sai_ui::quick_glyph(p, r, c, glyph)
        })
        .clicked()
        {
            self.toggle_zoom_fit();
        }
        if sai_ui::quick_button(ui, b, false, true, false, tr("Увеличить"), |p, r, c| {
            sai_ui::quick_glyph(p, r, c, "plus")
        })
        .clicked()
        {
            self.set_zoom(self.zoom * 1.25);
        }
        if sai_ui::quick_button(ui, b, false, true, false, tr("Уменьшить"), |p, r, c| {
            sai_ui::quick_glyph(p, r, c, "minus")
        })
        .clicked()
        {
            self.set_zoom(self.zoom / 1.25);
        }
        let current = format!("{:.0}%", self.zoom * self.ppp * 100.0);
        let mut pick = None;
        egui::ComboBox::from_id_salt("zoom")
            .selected_text(current)
            .width(64.0)
            .show_ui(ui, |ui| {
                for z in ZOOMS {
                    if ui.selectable_label(false, format!("{z}%")).clicked() {
                        pick = Some(z / 100.0);
                    }
                }
            });
        if let Some(z) = pick {
            self.set_zoom(z / self.ppp);
        }
    }

    /// Кнопки холста для нижней строки окна: отмена, выделение, масштаб, поворот,
    /// сглаживание, прямая и линейка. Рисуются внутри общей горизонтали со строкой
    /// состояния (панель «status»).
    fn quick_bar(&mut self, ui: &mut egui::Ui) {
        let b = Vec2::splat(20.0);
        if sai_ui::quick_button(
            ui,
            b,
            false,
            self.doc.can_undo(),
            false,
            &keys::hint(tr("Отменить (Ctrl+Z)")),
            |p, r, c| sai_ui::quick_glyph(p, r, c, "undo"),
        )
        .clicked()
        {
            self.undo();
        }
        if sai_ui::quick_button(
            ui,
            b,
            false,
            self.doc.can_redo(),
            false,
            &keys::hint(tr("Повторить (Ctrl+Y)")),
            |p, r, c| sai_ui::quick_glyph(p, r, c, "redo"),
        )
        .clicked()
        {
            self.redo();
        }
        ui.separator();
        let has_sel = !self.doc.selection.is_empty();
        if sai_ui::quick_button(ui, b, false, has_sel, false, &keys::hint(tr("Снять выделение (Ctrl+D)")), |p, r, c| sai_ui::quick_glyph(p, r, c, "deselect")).clicked() {
            self.deselect();
        }
        if sai_ui::quick_button(ui, b, false, true, false, tr("Инвертировать выделение"), |p, r, c| sai_ui::quick_glyph(p, r, c, "invert")).clicked() {
            self.invert_selection();
        }
        if sai_ui::quick_button(ui, b, self.show_selection, true, false, &keys::hint(tr("Показать выделение (Ctrl+H)")), |p, r, c| sai_ui::quick_glyph(p, r, c, "eye")).clicked() {
            self.show_selection = !self.show_selection;
        }
        ui.label(tr("Выделение"));
        ui.separator();
        // Показ масштаба (显示比例) перенесён в правый верхний угол, слева от зеркала вида.
        let deg = self.view_angle.to_degrees();
        let mut pick_angle = None;
        egui::ComboBox::from_id_salt("angle")
            .selected_text(format!("{:+.1}°", deg))
            .width(56.0)
            .show_ui(ui, |ui| {
                for a in [-180.0f32, -135.0, -90.0, -45.0, -30.0, -15.0, 0.0, 15.0, 30.0, 45.0, 90.0, 135.0, 180.0] {
                    if ui.selectable_label((deg - a).abs() < 0.05, format!("{a:+}°")).clicked() {
                        pick_angle = Some(a);
                    }
                }
            });
        if let Some(a) = pick_angle {
            self.view_angle = a.to_radians();
        }
        for (g, tip, step) in [
            ("ccw", &keys::hint(tr("Повернуть вид против часовой (Shift+PageUp)")), -15.0f32),
            ("cw", &keys::hint(tr("Повернуть вид по часовой (Shift+PageDown)")), 15.0),
            ("reset", &keys::hint(tr("Сбросить поворот (Shift+Home)")), 0.0),
        ] {
            if sai_ui::quick_button(ui, b, false, true, false, tip, |p, r, c| sai_ui::quick_glyph(p, r, c, g)).clicked() {
                self.rotate_view(step);
            }
        }
        if sai_ui::quick_button(ui, b, self.view_flip, true, false, &keys::hint(tr("Отразить вид (H)")), |p, r, c| {
            sai_ui::quick_glyph(p, r, c, "flip")
        })
        .clicked()
        {
            self.view_flip = !self.view_flip;
        }
        ui.separator();
        ui.label(tr("Сглаживание"));
        egui::ComboBox::from_id_salt("stab")
            .selected_text(self.stabilizer.label())
            .width(44.0)
            .height(420.0)
            .show_ui(ui, |ui| {
                for v in paint_core::stabilizer::Level::all() {
                    ui.selectable_value(&mut self.stabilizer, v, v.label());
                }
            });
        if sai_ui::quick_button(ui, b, self.straight, true, false, tr("Прямая линия: каждый штрих — прямая (Shift + нажатие — прямая от конца прошлого штриха)"), |p, r, c| sai_ui::quick_glyph(p, r, c, "line")).clicked() {
            self.straight = !self.straight;
        }
        if sai_ui::quick_button(ui, b, self.ruler.ignore, self.ruler.visible, false, tr("Не замечать линейку"), |p, r, c| {
            sai_ui::quick_glyph(p, r, c, "ruler")
        })
        .clicked()
        {
            self.ruler.ignore = !self.ruler.ignore;
        }
    }

    /// Отделённые панели (Separate User Interface Panel в SAI) — каждая в своём окне системы;
    /// закрыть окно — панель возвращается на место.
    fn separate_panels(&mut self, ctx: &egui::Context) {
        self.separate_panels_inner(ctx);
    }

    /// Конец показа стыкуемых панелей (дерево вкладок на это время вынуто): отложенное
    /// сохранение настроек.
    fn finish_panels(&mut self) {
        self.panels_busy.set(false);
        if self.save_later.take() {
            self.save_settings();
        }
    }

    fn separate_panels_inner(&mut self, ctx: &egui::Context) {
        for i in [3usize, 2, 1, 0] {
            if !(self.win.separate[i] && self.win.show[i]) {
                continue;
            }
            let size = [[186.0, 250.0], [186.0, 520.0], [236.0, 300.0], [236.0, 600.0]][i];
            let title = format!("{} — GrazySAI", tr(SHOW_NAMES[i]));
            let id = egui::ViewportId::from_hash_of(("panel", i));
            let builder = egui::ViewportBuilder::default().with_title(title.clone()).with_inner_size(size).with_min_inner_size([120.0, 80.0]);
            let mut closed = false;
            ctx.show_viewport_immediate(id, builder, |ctx, class| {
                // в окне — только эта панель
                let body = |app: &mut Self, ui: &mut egui::Ui| {
                    egui::ScrollArea::vertical().id_salt(("panel_scroll", i)).show(ui, |ui| {
                        if i >= 2 {
                            app.left_panel(ui, i == 2, i == 3);
                        } else {
                            app.right_panel(ui, i == 0, i == 1);
                        }
                    });
                };
                if class == egui::ViewportClass::Embedded {
                    // система не даёт второго окна — плавающее окно внутри главного
                    let mut open = true;
                    crate::sai_ui::dialog(&title).id(egui::Id::new(("panel_win", i))).open(&mut open).default_size(size).show(ctx, |ui| body(self, ui));
                    closed = !open;
                } else {
                    egui::CentralPanel::default().show(ctx, |ui| body(self, ui));
                    closed = ctx.input(|inp| inp.viewport().close_requested());
                }
            });
            if closed {
                self.win.separate[i] = false;
                self.save_settings();
            }
        }
    }

    /// Колонка цвета и инструментов: `color` и `tools` — какие её части рисовать (в отделённом
    /// окне и во вкладке — одна).
    fn left_panel(&mut self, ui: &mut egui::Ui, color: bool, tools: bool) {
        if color {
        // Переключатели панели цвета, как у образца: круг, ползунки RGB, ползунки HSV — каждый
        // показывается или прячется отдельно.
        ui.horizontal(|ui| {
            let b = Vec2::splat(18.0);
            if sai_ui::icon_button(ui, b, self.color_views[0], true, tr("Цветовой круг"), |p, r, c| {
                sai_ui::glyph_or_bmp(p, r, c, "view_wheel")
            })
            .clicked()
            {
                self.color_views[0] = !self.color_views[0];
            }
            for (i, tip, g) in [(1, tr("Ползунки RGB"), "view_rgb"), (2, tr("Ползунки HSV"), "view_hsv")] {
                if sai_ui::icon_button(ui, b, self.color_views[i], true, tip, |p, r, c| {
                    sai_ui::glyph_or_bmp(p, r, c, g)
                })
                .clicked()
                {
                    self.color_views[i] = !self.color_views[i];
                }
            }
            if sai_ui::icon_button(ui, b, self.color_views[3], true, tr("Смеситель цвета"), |p, r, c| {
                sai_ui::glyph_or_bmp(p, r, c, "view_mix")
            })
            .clicked()
            {
                self.color_views[3] = !self.color_views[3];
            }
            if sai_ui::icon_button(ui, b, self.color_views[4], true, tr("Образцы цвета"), |p, r, c| {
                sai_ui::glyph_or_bmp(p, r, c, "view_swatch")
            })
            .clicked()
            {
                self.color_views[4] = !self.color_views[4];
            }
            if sai_ui::icon_button(ui, b, self.color_views[5], true, tr("Черновик"), |p, r, c| {
                sai_ui::glyph_or_bmp(p, r, c, "view_draft")
            })
            .clicked()
            {
                self.color_views[5] = !self.color_views[5];
            }
        });
        if self.color_views[0] {
            ui.vertical_centered(|ui| {
                sai_ui::color_wheel(ui, &mut self.hsv, 178.0);
            });
        }
        if self.color_views[1] {
            let c = sai_ui::hsv_to_rgb(self.hsv[0], self.hsv[1], self.hsv[2]);
            let mut rgb = [c.r() as f32, c.g() as f32, c.b() as f32];
            let mut moved = false;
            for (i, name) in ["R", "G", "B"].into_iter().enumerate() {
                let base = rgb;
                moved |= sai_ui::channel_slider(ui, name, &mut rgb[i], 255.0, |t| {
                    let mut v = base.map(|x| x as u8);
                    v[i] = (t * 255.0).round() as u8;
                    Color32::from_rgb(v[0], v[1], v[2])
                });
            }
            if moved {
                let hsv = sai_ui::rgb_to_hsv(Color32::from_rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8));
                // у серого тон не определён — прежний тон оставить
                let hue = if hsv[1] == 0.0 { self.hsv[0] } else { hsv[0] };
                self.hsv = [hue, hsv[1], hsv[2]];
            }
        }
        if self.color_views[2] {
            // как в SAI 2017: тон 0–359, насыщенность и яркость (светлота) 0–100 в режиме
            // «Окно → Режим ползунков HSV» (V-HSV, HSL, HSV)
            let hsv = self.hsv;
            let mode = self.win.hsv_mode;
            let (a, b) = sai_ui::sliders_from_hsv(mode, hsv[1], hsv[2]);
            let mut h = (hsv[0] * 360.0).round();
            let (mut sat, mut val) = ((a * 100.0).round(), (b * 100.0).round());
            let rgb_of = |a: f32, b: f32| {
                let (s, v) = sai_ui::hsv_from_sliders(mode, a, b);
                sai_ui::hsv_to_rgb(hsv[0], s, v)
            };
            if sai_ui::channel_slider(ui, "H", &mut h, 359.0, |t| sai_ui::hsv_to_rgb(t * 359.0 / 360.0, 1.0, 1.0)) {
                self.hsv[0] = h / 360.0;
            }
            if sai_ui::channel_slider(ui, "S", &mut sat, 100.0, |t| rgb_of(t, b)) {
                let (s, v) = sai_ui::hsv_from_sliders(mode, sat / 100.0, b);
                self.hsv[1] = s;
                self.hsv[2] = v;
            }
            if sai_ui::channel_slider(ui, if mode == 1 { "L" } else { "V" }, &mut val, 100.0, |t| rgb_of(a, t)) {
                let (s, v) = sai_ui::hsv_from_sliders(mode, a, val / 100.0);
                self.hsv[1] = s;
                self.hsv[2] = v;
            }
        }
        if self.color_views[3] {
            let current = self.color();
            ui.add_space(2.0);
            for r in 0..4 {
                if let Some(c) = sai_ui::mixer_row(ui, &mut self.mixer[r], &mut self.mixer_pos[r], current) {
                    self.set_color(c);
                }
            }
        }
        if self.color_views[4] {
            if self.swatch_sets.len() > 1 {
                let mut pick = None;
                egui::ComboBox::from_id_salt("swatch_set").selected_text(self.swatch_sets[self.swatch_set].0.clone()).width(ui.available_width() - 8.0).show_ui(ui, |ui| {
                    for (k, (name, _)) in self.swatch_sets.iter().enumerate() {
                        if ui.selectable_label(k == self.swatch_set, name).clicked() {
                            pick = Some(k);
                        }
                    }
                });
                if let Some(k) = pick {
                    self.switch_swatch_set(k);
                }
            }
            let labels = [tr("Зарегистрировать цвет"), tr("Удалить цвет")];
            match sai_ui::swatches(ui, &self.swatches, &mut self.swatch_sel, labels, [10.0, 12.0, 14.0][self.win.swatch_size.min(2) as usize]) {
                Some(sai_ui::SwatchAction::Pick(c)) => self.set_color(c),
                Some(sai_ui::SwatchAction::Register(i)) => self.swatches[i] = Some(self.color()),
                Some(sai_ui::SwatchAction::Delete(i)) => self.swatches[i] = None,
                None => {}
            }
        }
        if self.color_views[5] {
            self.scratch_pad(ui);
        }
        ui.add_space(4.0);
        }
        if !tools {
            return;
        }
        // Общие инструменты и два цвета.
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                let b = Vec2::splat(24.0);
                ui.horizontal(|ui| {
                    for (g, tip, tool) in [
                        ("select", tr("Выделение (M): Shift — добавить, Alt — вычесть"), Tool::Marquee),
                        ("lasso", tr("Лассо (L): Shift — добавить, Alt — вычесть"), Tool::Lasso),
                        ("wand", tr("Волшебная палочка (W): Shift — добавить, Alt — вычесть"), Tool::Wand),
                    ] {
                        if sai_ui::icon_button(ui, b, self.tool == tool, true, tip, |p, r, c| sai_ui::glyph_or_bmp(p, r, c, g)).clicked() {
                            self.tool = tool;
                        }
                    }
                    if sai_ui::icon_button(ui, b, self.tool == Tool::Fill, true, &keys::hint(tr("Заливка (Alt+Delete — залить выделенное)")), |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "bucket")).clicked() {
                        self.tool = Tool::Fill;
                    }
                    if sai_ui::icon_button(ui, b, self.tool == Tool::Brush && self.kind() == ToolKind::EncloseFill, true, tr("Обводка и заливка: обвести область и залить замкнутое"), |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "enclosefill")).clicked() {
                        if let Some(i) = self.brushes.iter().position(|b| b.kind == ToolKind::EncloseFill) {
                            self.brush = i;
                        } else {
                            let group = self.brushes.get(self.brush).map_or(0, |b| b.group);
                            let mut t = ToolKind::EncloseFill.new_tool();
                            t.group = group;
                            self.brushes.push(t);
                            self.brush = self.brushes.len() - 1;
                        }
                        self.tool = Tool::Brush;
                    }
                    if sai_ui::icon_button(ui, b, self.tool == Tool::Text, true, tr("Текст: щелчок — новая надпись, по текстовому слою — правка"), |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "text")).clicked() {
                        self.tool = Tool::Text;
                    }
                });
                ui.horizontal(|ui| {
                    if sai_ui::icon_button(
                        ui,
                        b,
                        self.tool == Tool::Move,
                        true,
                        &keys::hint(tr("Перемещение слоя или выделенного (Ctrl + перетаскивание, Alt+стрелки)")),
                        |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "move"),
                    )
                    .clicked()
                    {
                        self.tool = Tool::Move;
                    }
                    if sai_ui::icon_button(
                        ui,
                        b,
                        self.tool == Tool::Zoom,
                        true,
                        tr("Масштаб: щелчок — крупнее, Alt+щелчок — мельче"),
                        |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "zoom"),
                    )
                    .clicked()
                    {
                        self.tool = Tool::Zoom;
                    }
                    if sai_ui::icon_button(ui, b, self.tool == Tool::RotateView, true, tr("Поворот вида: тянуть по холсту, двойной щелчок — сброс"), |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "rotate")).clicked() {
                        self.tool = Tool::RotateView;
                    }
                    if sai_ui::icon_button(
                        ui,
                        b,
                        self.tool == Tool::Hand,
                        true,
                        tr("Рука (пробел)"),
                        |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "hand"),
                    )
                    .clicked()
                    {
                        self.tool = Tool::Hand;
                    }
                    if sai_ui::icon_button(
                        ui,
                        b,
                        self.tool == Tool::Picker,
                        true,
                        &keys::hint(tr("Пипетка (Alt)")),
                        |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "picker"),
                    )
                    .clicked()
                    {
                        self.tool = Tool::Picker;
                    }
                });
            });
            // основной и фоновый цвет, обмен
            // Правый край плашки цветов совпадает с правым краем сетки кистей,
            // а не «плывёт» от ширины столбца инструментов.
            let color_w = 52.0;
            let color_x = (ui.max_rect().right() - color_w).max(ui.cursor().left());
            if color_x > ui.cursor().left() {
                ui.add_space(color_x - ui.cursor().left());
            }
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(color_w, 50.0), egui::Sense::click());
            let p = ui.painter();
            let back = Rect::from_min_size(rect.min + Vec2::new(18.0, 20.0), Vec2::splat(26.0));
            p.rect_filled(back, 0.0, self.back);
            p.rect_stroke(back, 0.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
            let fore = Rect::from_min_size(rect.min + Vec2::new(2.0, 2.0), Vec2::splat(26.0));
            if self.transparent {
                sai_ui::checker(p, fore, 6.5);
            } else {
                p.rect_filled(fore, 0.0, self.color());
            }
            p.rect_stroke(fore, 0.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
            let swap = Rect::from_min_size(rect.min + Vec2::new(34.0, 2.0), Vec2::splat(14.0));
            sai_ui::glyph(p, swap, sai_ui::ink(), "cw");
            let clear = Rect::from_min_size(rect.min + Vec2::new(2.0, 34.0), Vec2::splat(12.0));
            sai_ui::checker(p, clear, 3.0);
            if self.transparent {
                p.rect_stroke(clear.expand(1.0), 0.0, egui::Stroke::new(1.0_f32, sai_ui::select_edge()));
            }
            let at = response.interact_pointer_pos();
            if response.clicked() && at.is_some_and(|q| swap.expand(2.0).contains(q)) {
                self.swap_colors();
            }
            // клетка — «прозрачный цвет» (как в SAI)
            if response.clicked() && at.is_some_and(|q| clear.expand(2.0).contains(q)) {
                self.transparent = !self.transparent;
            }
            response.on_hover_text(tr("Стрелка — поменять цвета; клетка — прозрачный цвет (кисть стирает)"));
        });
        ui.add_space(2.0);
        // Пресеты: раньше это было отдельное плавающее окно, теперь — прямо здесь,
        // на месте сетки кистей. Панель всегда на виду, тянуть заголовок не нужно.
        self.presets_panel(ui, 36.0 * 3.0 + 2.0);
        ui.add_space(4.0);
        let lw = sai_ui::label_w(
            ui,
            64.0,
            &[
                tr("Трансформация"), tr("Допуск"), tr("Режим"), tr("Жесткость"), tr("Размер"), tr("Минимальный"),
                tr("Плотн."), tr("Мин. Плотн."), tr("Смешивание"), tr("Разбавление"), tr("Стойкость"),
                tr("Порог размыт."), tr("   Усил. плотн."), tr("Перспектива"),
            ],
        );
        let w = ui.available_width() - lw - 8.0;
        let mut finish = None;
        if let Some(t) = self.transform.as_mut() {
            sai_ui::row(ui, tr("Трансформация"), lw, true, |ui| {
                use paint_core::resample::Mode;
                let name = |m: Mode| match m {
                    Mode::Nearest => tr("Ближайший"),
                    Mode::Bilinear => tr("Билинейный"),
                    Mode::Bicubic => tr("Бикубический"),
                    Mode::Lanczos2 => tr("Ланцош 2"),
                    Mode::Lanczos3 => tr("Ланцош 3"),
                };
                let before = t.mode;
                egui::ComboBox::from_id_salt("tmode").selected_text(name(t.mode)).width(w - 8.0).show_ui(ui, |ui| {
                    for m in [Mode::Nearest, Mode::Bilinear, Mode::Bicubic, Mode::Lanczos2, Mode::Lanczos3] {
                        ui.selectable_value(&mut t.mode, m, name(m));
                    }
                });
                if t.mode != before {
                    t.dirty = true;
                }
            });
            for (k, name) in [
                (TransformKind::Free, tr("Свободно")),
                (TransformKind::Resize, tr("Изменить размер")),
                (TransformKind::Deform, tr("Деформация")),
                (TransformKind::Rotate, tr("Поворот")),
                (TransformKind::Lattice, tr("Решётка")),
                (TransformKind::Mesh, tr("Сетка")),
            ] {
                ui.radio_value(&mut self.transform_kind, k, name);
            }
            if self.transform_kind.grid().is_some() {
                // деление сетки и складки — как в SAI 2 Alpha 2026
                ui.horizontal(|ui| {
                    ui.label(tr("Деление"));
                    egui::ComboBox::from_id_salt("griddiv").selected_text(format!("{} × {}", self.grid_div[0], self.grid_div[1])).show_ui(ui, |ui| {
                        for n in 2..=5u8 {
                            if ui.selectable_label(self.grid_div == [n, n], format!("{n} × {n}")).clicked() {
                                self.grid_div = [n, n];
                            }
                        }
                    });
                    ui.add(egui::DragValue::new(&mut self.grid_div[0]).range(1..=32));
                    ui.label("×");
                    ui.add(egui::DragValue::new(&mut self.grid_div[1]).range(1..=32));
                });
                ui.horizontal(|ui| {
                    ui.label(tr("Наложение"));
                    ui.radio_value(&mut self.grid_blend, false, tr("Поверх"));
                    ui.radio_value(&mut self.grid_blend, true, tr("Смешать"));
                });
            }
            sai_ui::row(ui, tr("Перспектива"), lw, true, |ui| {
                let mut v = self.transform_perspective as f32;
                if sai_ui::bar(ui, &mut v, 0.0, 100.0, format!("{}", self.transform_perspective), w, true).changed() {
                    self.transform_perspective = v.round().clamp(0.0, 100.0) as u8;
                    t.perspective = self.transform_perspective as f64 / 100.0;
                    t.dirty = true;
                }
            });
            ui.horizontal(|ui| {
                if ui.button(keys::hint(tr("Применить (Enter)"))).clicked() {
                    finish = Some(true);
                }
                if ui.button(keys::hint(tr("Отмена (Esc)"))).clicked() {
                    finish = Some(false);
                }
            });
            ui.add_space(4.0);
        }
        if finish.is_none() && self.transform.as_ref().is_some_and(|t| t.drag.is_none()) {
            self.ensure_grid();
        }
        if let Some(apply) = finish {
            self.finish_transform(apply);
        } else if self.transform.as_ref().is_some_and(|t| t.dirty && t.drag.is_none()) {
            self.update_transform(false);
        }
        if self.doc.layer(&self.selected).is_some_and(|l| l.vector.as_ref().is_some_and(|v| &v.kind == b"shap")) {
            use paint_formats::linework::ShapeKind;
            ui.label(tr("Фигура (протяните на холсте):"));
            ui.horizontal_wrapped(|ui| {
                for (k, name) in [(ShapeKind::Rectangle, tr("Прямоугольник")), (ShapeKind::Ellipse, tr("Эллипс")), (ShapeKind::Triangle, tr("Треугольник"))] {
                    if ui.selectable_label(self.shape_tool == ShapeTool::Template && self.shape_kind == k, name).clicked() {
                        self.shape_kind = k;
                        self.shape_tool = ShapeTool::Template;
                        self.tool = Tool::Brush;
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                for (t, name, tip) in [
                    (ShapeTool::Curve, tr("Кривая"), tr("Щелчками поставить точки; двойной щелчок или Enter — закончить, Esc — отменить, Ctrl+Z — убрать точку")),
                    (ShapeTool::Color, tr("Цвет"), tr("Щелчок по фигуре — перекрасить в основной цвет")),
                    (ShapeTool::Edit, tr("Узлы"), tr("Двигать узлы")),
                ] {
                    if ui.selectable_label(self.shape_tool == t, name).on_hover_text(tip).clicked() {
                        self.shape_tool = t;
                        self.tool = Tool::Brush;
                    }
                }
            });
            ui.add_space(4.0);
        }
        if self.doc.layer(&self.selected).is_some_and(|l| l.vector.as_ref().is_some_and(|v| &v.kind == b"liwk")) {
            ui.label(tr("Инструменты контура:"));
            ui.horizontal_wrapped(|ui| {
                for (t, name, tip) in [
                    (LineTool::Pen, tr("Перо"), tr("Рисовать кривые")),
                    (LineTool::Line, tr("Линия"), tr("Щелчками поставить точки; двойной щелчок или Enter — закончить, Esc — отменить, Ctrl+Z — убрать точку")),
                    (LineTool::Curve, tr("Кривая"), tr("Щелчками поставить точки; двойной щелчок или Enter — закончить, Esc — отменить, Ctrl+Z — убрать точку")),
                    (LineTool::Eraser, tr("Ластик"), &keys::hint(tr("Удалить путь, которого коснулись (E)"))),
                    (LineTool::Weight, tr("Толщина"), tr("Задать путям размер кисти")),
                    (LineTool::Color, tr("Цвет"), tr("Перекрасить пути в основной цвет")),
                    (LineTool::Edit, tr("Узлы"), &keys::hint(tr("Двигать узлы (I)"))),
                    (LineTool::Pressure, tr("Нажим"), &keys::hint(tr("Нажим узла: тянуть вверх или вниз (P)"))),
                ] {
                    if ui.selectable_label(self.line_tool == t, name).on_hover_text(tip).clicked() {
                        self.line_tool = t;
                        self.tool = Tool::Brush;
                    }
                }
            });
            ui.add_space(4.0);
        }
        if matches!(self.tool, Tool::Wand | Tool::Fill) {
            let tol = &mut self.wand_tolerance;
            sai_ui::row(ui, tr("Допуск"), lw, true, |ui| {
                let mut v = *tol as f32;
                let text = format!("{}", *tol);
                if sai_ui::bar(ui, &mut v, 0.0, 255.0, text, w, true).changed() {
                    *tol = v.round().clamp(0.0, 255.0) as u8;
                }
            });
            self.gap_rows(ui, lw, w);
            ui.label(egui::RichText::new(tr("Тяните по холсту: влево — меньше, вправо — больше")).small().weak());
            ui.add_space(4.0);
        }
        self.tool_buttons(ui);
        if self.tool == Tool::Lasso {
            ui.label(tr("Режим выделения:"));
            ui.radio_value(&mut self.lasso_polygon, false, tr("Свободно"));
            ui.radio_value(&mut self.lasso_polygon, true, tr("Многоугольник"))
                .on_hover_text(tr("Щелчки ставят вершины; Enter или двойной щелчок — закрыть, Esc — отменить"));
            ui.checkbox(&mut self.lasso_aa, tr("Сглаживание края"));
            ui.add_space(4.0);
        }
        if self.tool == Tool::Brush && self.kind() == ToolKind::Gradient {
            self.gradient_panel(ui);
            return;
        }
        if self.tool == Tool::Brush && self.kind() == ToolKind::Liquify {
            self.liquify_panel(ui, lw, w);
            return;
        }
        if self.tool == Tool::Brush && self.kind() == ToolKind::Willow {
            self.willow_panel(ui, lw, w);
            return;
        }
        if self.tool == Tool::Text {
            self.text_panel(ui, lw, w);
            return;
        }
        self.font_scroll = true;
        if self.tool == Tool::Brush && self.kind() == ToolKind::LassoFill {
            self.lasso_fill_panel(ui, lw, w);
            return;
        }
        if self.tool == Tool::Brush && self.kind() == ToolKind::EncloseFill {
            self.enclose_fill_panel(ui, lw, w);
            return;
        }
        if self.tool == Tool::Brush && self.kind() == ToolKind::Bucket {
            let tol = &mut self.wand_tolerance;
            sai_ui::row(ui, tr("Допуск"), lw, true, |ui| {
                let mut v = *tol as f32;
                let text = format!("{}", *tol);
                if sai_ui::bar(ui, &mut v, 0.0, 255.0, text, w, true).changed() {
                    *tol = v.round().clamp(0.0, 255.0) as u8;
                }
            });
            self.gap_rows(ui, lw, w);
            ui.label(egui::RichText::new(tr("Тяните по холсту: влево — меньше, вправо — больше")).small().weak());
            return;
        }
        // настройки кисти — только у кистей (как в SAI: у выделения, перемещения, вида их нет)
        if self.tool != Tool::Brush {
            return;
        }
        // Папку `tips` можно пополнить при работающей программе: раз в секунду сверяем слепок и
        // пересобираем список (без этого новый отпечаток появлялся бы только после перезапуска).
        if self.tip_scan_at.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1)) {
            self.tip_scan_at = Some(Instant::now());
            let stamp = paint_core::paper::tips_stamp();
            if self.tip_stamp != Some(stamp) {
                self.tip_stamp = Some(stamp);
                paint_core::paper::forget_tips();
                self.grain_names = None;
                self.tip_grid_tex.clear();
            }
        }
        if self.grain_names.is_none() {
            use paint_core::paper::names_of;
            // узоры «渗化» — и встроенные, и добавленные пользователем (`blot_names` объединяет
            // корневую папку программы и свою папку настроек)
            self.grain_names = Some((paint_core::paper::blot_names(), names_of("brushtex"), names_of("bristle"), paint_core::paper::tip_names()));
        }
        // Одна сетка для всех строк кисти: подписи/переключатели слева, значения — в
        // фиксированной правой колонке. Так «大小/最小/浓度/强度/笔尖/粗细/旋转» имеют
        // один и тот же левый и правый край.
        let panel_w = ui.max_rect().width();
        // «Правая сторона без кнопок — 50 %»: полосы/поля занимают ровно половину
        // ширины панели и прижаты к правому краю. Кнопки (`p`, `×1`, `随笔画`)
        // добавляются слева и в эти 50 % не входят.
        let right_w = (panel_w * 0.50).max(80.0);
        let lw = (panel_w - right_w - 8.0).max(64.0);
        let w = right_w;
        // своя динамика из плагинов: «id/имя» → подпись
        // список размеров по умолчанию сверху; флажок «под настройками кисти» переносит его вниз
        let (size_bottom, size_numbers) = (self.win.size_list_bottom, self.win.size_numbers);
        let current_size = self.brushes[self.brush].params.size;
        let mut pick = None;
        // размер правят полосой или сеткой размеров — кружок показывается в центре холста
        let mut size_drag = false;
        if !size_bottom {
            ui.add_space(4.0);
            pick = size_grid(ui, current_size, size_numbers, true);
            ui.add_space(4.0);
        }
        self.brush_preview_ui(ui, lw + w);
        // Межстрочный интервал в настройках кисти — вдвое больше базового (3 → 6 px).
        ui.spacing_mut().item_spacing.y = 6.0;
        let mut size_range = self.size_range as usize;
        let tool = &mut self.brushes[self.brush];
        let tool = &mut tool.brush;
        if tool.kind == ToolKind::PixelPen {
            let argb = &mut tool.argb_pick;
            sai_ui::row(ui, tr("Пипетка"), lw, true, |ui| {
                let names = [tr("Обычная"), tr("Цвет слоя (ARGB)")];
                egui::ComboBox::from_id_salt("argbpick").selected_text(names[*argb as usize]).width(w - 8.0).show_ui(ui, |ui| {
                    ui.selectable_value(argb, false, names[0]);
                    ui.selectable_value(argb, true, names[1]).on_hover_text(tr("Цвет и прозрачность точки текущего слоя; прозрачная точка — перо стирает"));
                });
            });
        }
        // Разделы «Россыпь / Форма / Текстура / Динамика / Разное» переехали в плавающее окно
        // «Параметры кисти»; здесь остаются только строки верхней части, как в SAI 2.
        let (brush, _grain, _dyns, _dyn_plugin, _anti_hook) = (&mut tool.params, &mut tool.grain, &mut tool.dynamics, &mut tool.dyn_plugin, &mut tool.anti_hook);
        // режим наложения мазка — у пера эффектов и разброса (у остальных в SAI он неактивен)
        let has_mode = brush.effect.is_some();
        sai_ui::row(ui, tr("Режим"), lw, has_mode, |ui| {
            let cur = brush.effect.unwrap_or(BlendMode::Normal);
            let shown = MODES.iter().find(|(m, _)| *m == cur).map_or(tr("Обычный"), |(_, n)| tr(n));
            ui.add_enabled_ui(has_mode, |ui| {
                egui::ComboBox::from_id_salt("paintmode").selected_text(shown).width(w).height(500.0).show_ui(ui, |ui| {
                    for (m, n) in MODES {
                        if ui.selectable_label(cur == m, tr(n)).clicked() {
                            brush.effect = Some(m);
                        }
                    }
                });
            });
        });
        sai_ui::row_two(ui, tr("Жесткость"), lw, 0.0, w, true, |_ui| {}, |ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            for (i, step) in paint_core::brush::HARDNESS_STEPS.iter().enumerate() {
                let sel = (brush.hardness - step).abs() < 0.01;
                if sai_ui::icon_button(
                    ui,
                    Vec2::new(w / 5.0 - 1.0, sai_ui::CTRL_H),
                    sel,
                    true,
                    &trf("Ступень {0}", &[&(i + 1)]),
                    |p, r, c| sai_ui::hardness_icon(p, r, i, c),
                )
                .clicked()
                {
                    brush.hardness = *step;
                }
            }
        });
        let ranges = SIZE_RANGES;
        let fits = |r: usize| brush.size >= ranges[r].1 - 1e-3 && brush.size <= ranges[r].2 + 1e-3;
        if !fits(size_range) {
            size_range = (0..ranges.len()).find(|&r| fits(r)).unwrap_or(ranges.len() - 1);
        }
        let mut new_range = None;
        let menu_w = (w * 1.75).max(180.0);
        let (name, lo, hi) = ranges[size_range];
        let scale = name.strip_prefix('×').unwrap_or(name);
        let step = if hi <= 10.0 { 0.1 } else if hi <= 100.0 { 0.5 } else { 1.0 };
        // Блок стрелки вплотную по содержимому: 16 px до числа + ширина множителя + 1 px запаса.
        // Раньше было фиксированных 40 px, и у коротких диапазонов («5») между числом и «−»
        // оставалась пустая полоса. Теперь блок прижат к степперу с общим зазором SIDE_GAP.
        let side_w = (16.0 + sai_ui::text_w(ui.painter(), scale, 12.0) + 1.0).ceil();
        sai_ui::row_two(ui, tr("Размер"), lw, side_w, w, true, |ui| {
            // Как в образце: стрелка диапазона и множитель слева снаружи, без рамки.
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(side_w, sai_ui::CTRL_H), egui::Sense::click());
            let popup = ui.make_persistent_id("size_range_popup");
            if resp.clicked() {
                ui.memory_mut(|m| m.toggle_popup(popup));
            }
            let c = egui::pos2(rect.left() + 6.0, rect.center().y + 0.5);
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 5.0, c.y - 3.0),
                    egui::pos2(c.x + 5.0, c.y - 3.0),
                    egui::pos2(c.x, c.y + 4.0),
                ],
                sai_ui::ink(),
                egui::Stroke::NONE,
            ));
            ui.painter().text(
                egui::pos2(rect.left() + 16.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                scale,
                egui::FontId::proportional(12.0),
                sai_ui::ink(),
            );
            let _ = resp.clone().on_hover_text(tr("Диапазон размера"));
            egui::popup_below_widget(ui, popup, &resp, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                ui.set_min_width(menu_w);
                ui.set_max_width(menu_w);
                ui.spacing_mut().item_spacing = Vec2::new(0.0, 1.5);
                let item_h = sai_ui::CTRL_H * 1.5;
                for (r, (name, lo, hi)) in ranges.iter().enumerate() {
                    let selected = size_range == r;
                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::new(menu_w, item_h), egui::Sense::click());
                    let p = ui.painter();
                    if response.hovered() {
                        p.rect_filled(rect, sai_ui::RADIUS, sai_ui::gray(238));
                    }
                    let c = egui::pos2(rect.left() + 11.0, rect.center().y);
                    p.circle_filled(c, 6.0, sai_ui::gray(255));
                    p.circle_stroke(c, 6.0, egui::Stroke::new(1.0_f32, sai_ui::gray(110)));
                    if selected {
                        p.circle_filled(c, 3.0, sai_ui::ink());
                    }
                    p.text(
                        egui::pos2(rect.left() + 22.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        name,
                        egui::FontId::proportional(12.0),
                        sai_ui::ink(),
                    );
                    let ranges_text = if *lo < 1.0 {
                        format!("({:.1} .. {:.1})", lo, hi)
                    } else {
                        format!("({:.0} .. {:.0})", lo, hi)
                    };
                    p.text(
                        egui::pos2(rect.left() + 88.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        ranges_text,
                        egui::FontId::proportional(12.0),
                        sai_ui::gray(90),
                    );
                    if response.clicked() {
                        new_range = Some((r, *lo, *hi));
                        ui.close_menu();
                    }
                }
            });
        }, |ui| {
            let mut v = brush.size;
            let text = if step >= 1.0 || (v - v.round()).abs() < 1e-3 {
                format!("{:.0}", v)
            } else {
                format!("{:.1}", v)
            };
            let r = sai_ui::size_stepper(ui, &mut v, lo, hi, step, text, w);
            if r.changed() {
                brush.size = ((v / step).round() * step).clamp(lo, hi);
            }
            if r.changed() || r.is_pointer_button_down_on() {
                size_drag = true;
            }
        });
        if let Some((r, lo, hi)) = new_range {
            size_range = r;
            brush.size = brush.size.clamp(lo, hi);
            size_drag = true;
        }
        self.size_range = size_range as u8;
        // нажим на размер и на плотность — значок пера у строки, как в SAI 2
        let pen_toggle = |ui: &mut egui::Ui, on: &mut bool, tip: &str| {
            if sai_ui::toggle_box(ui, *on, true, tip, |p, r, c| sai_ui::glyph(p, r, c, "p")).clicked() {
                *on = !*on;
            }
        };
        let min_size_on = brush.size_by_pressure;
        sai_ui::row_two(
            ui,
            tr("Минимальный"),
            lw,
            16.0,
            w,
            true,
            |ui| {
                pen_toggle(ui, &mut brush.size_by_pressure, tr("Нажим меняет размер"));
            },
            |ui| {
                let on = min_size_on;
                let mut v = brush.min_size * 100.0;
                let text = format!("{:.0}%", v);
                if sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, on).changed() {
                    brush.min_size = (v.round() / 100.0).clamp(0.0, 1.0);
                }
            },
        );
        sai_ui::row_two(ui, tr("Плотн."), lw, 0.0, w, true, |_ui| {}, |ui| {
            let mut v = brush.density * 100.0;
            let text = format!("{:.0}", v);
            if sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, true).changed() {
                brush.density = (v.round() / 100.0).clamp(0.0, 1.0);
            }
        });
        let min_density_on = brush.density_by_pressure;
        sai_ui::row_two(
            ui,
            tr("Мин. Плотн."),
            lw,
            16.0,
            w,
            true,
            |ui| {
                pen_toggle(ui, &mut brush.density_by_pressure, tr("Нажим меняет плотность"));
            },
            |ui| {
                let on = min_density_on;
                let mut v = brush.min_density * 100.0;
                let text = format!("{:.0}%", v);
                if sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, on).changed() {
                    brush.min_density = (v.round() / 100.0).clamp(0.0, 1.0);
                }
            },
        );
        if let Some(mix) = brush.mix.as_mut() {
            // Смешивание с холстом (как у Кисти, Акварели и Маркера в SAI).
            let pct = |ui: &mut egui::Ui, label: &str, v: &mut f32| {
                sai_ui::row_two(ui, label, lw, 0.0, w, true, |_ui| {}, |ui| {
                    let mut t = *v * 100.0;
                    let text = format!("{:.0}", t);
                    if sai_ui::bar(ui, &mut t, 0.0, 100.0, text, w, true).changed() {
                        *v = (t.round() / 100.0).clamp(0.0, 1.0);
                    }
                });
            };
            if mix.smudge {
                // «Окрашивание»: флажок и доля цвета кисти; ниже «Нажима без окраски» — только тянет
                let mut on = mix.smudge_color > 0.0;
                if sai_ui::check(ui, &mut on, tr("Окрашивание")).changed() {
                    mix.smudge_color = if on { 0.2 } else { 0.0 };
                }
                if on {
                    pct(ui, tr("Окрашивание"), &mut mix.smudge_color);
                    pct(ui, tr("Нажим без окраски"), &mut mix.smudge_uncolor);
                }
            } else if mix.blur_only {
                pct(ui, tr("Ширина размытия"), &mut mix.blur_width);
            } else {
                // «Смешивание» с переключателем «p» у полосы: нажим на смешивание.
                // Раньше это был флажок внизу окна «Параметры кисти» — теперь он здесь,
                // как «p» у «Минимальный» и «Мин. Плотн.».
                let mut blend_press = mix.blend_by_pressure;
                sai_ui::row_two(
                    ui,
                    tr("Смешивание"),
                    lw,
                    16.0,
                    w,
                    true,
                    |ui| {
                        pen_toggle(ui, &mut blend_press, tr("Нажим на смешивание"));
                    },
                    |ui| {
                        // Раздел «Смешивание» выключен — слева показываем 0, не трогая
                        // сохранённое в настройках кисти значение. Потянули полосу — значение
                        // становится рабочим и раздел включается; параметры кисти следуют за ним.
                        let mut t = if mix.on { mix.blending * 100.0 } else { 0.0 };
                        let text = format!("{:.0}", t);
                        if sai_ui::bar(ui, &mut t, 0.0, 100.0, text, w, true).changed() {
                            let v = (t.round() / 100.0).clamp(0.0, 1.0);
                            mix.blending = v;
                            if v > 0.0 {
                                mix.on = true;
                            }
                        }
                    },
                );
                mix.blend_by_pressure = blend_press;
                pct(ui, tr("Разбавление"), &mut mix.dilution);
                pct(ui, tr("Стойкость"), &mut mix.persistence);
            }
        }
        // Ниже — пусто: разделы «Россыпь / Влажный край / Форма / Текстура / Динамика /
        // Разное / давление» переехали в отдельное плавающее окно «Параметры кисти»
        // (`brush_params_window`), рамка и ширина у него — как у окна пресетов.
        // Сетка размеров: кружок и число, 5 в ряд (или под настройками — если включён флажок).
        if size_bottom {
            pick = size_grid(ui, current_size, size_numbers, false);
        }
        if let Some(size) = pick {
            self.brushes[self.brush].params.size = size;
            size_drag = true;
        }
        if size_drag {
            self.size_preview_touch(ui.ctx());
        }
    }

    /// Кисти Photoshop `.abr` — каждая отдельным отпечатком в библиотеке; первая — у текущей кисти.
    fn add_abr(&mut self, path: &std::path::Path) {
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let list = match std::fs::read(path).map_err(Into::into).and_then(|d| paint_formats::brush_tip::abr(&d)) {
            Ok(l) => l,
            Err(e) => {
                self.status = trf("Кисть Photoshop не открылась: {0}", &[&e]);
                return;
            }
        };
        let mut first = None;
        let mut n = 0;
        for (name, st) in &list {
            if let Ok(saved) = paint_core::paper::save_tip(&format!("{stem} {name}"), st) {
                first.get_or_insert(saved);
                n += 1;
            }
        }
        if let Some(f) = first {
            self.brushes[self.brush].grain.tip = Some(f);
        }
        self.grain_names = None;
        self.status = trf("Отпечатков из кистей Photoshop: {0}; выбрать — «Форма → Отпечаток»", &[&n]);
    }

    /// Картинка или кисть GIMP — новый отпечаток текущего инструмента (копия в своей папке `tips`).
    fn add_tip(&mut self, path: &std::path::Path) {
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("abr")) {
            return self.add_abr(path);
        }
        let saved = paint_formats::brush_tip::load_all(path).and_then(|(name, cells, random)| Ok((paint_core::paper::save_tips(&name, &cells)?, random)));
        match saved {
            Ok((name, random)) => {
                self.brushes[self.brush].grain.tip = Some(name.clone());
                self.brushes[self.brush].grain.tip_random = random;
                self.grain_names = None;
                self.status = trf("Отпечаток «{0}» добавлен", &[&name]);
            }
            Err(e) => self.status = trf("Картинка не открылась: {0}", &[&e]),
        }
    }

    /// Картинка — новый узор «渗化» (серая 256×256 в своей папке `blotmap`); сразу выбран
    /// текущему инструменту. Если сила «渗化» была 0, включаем 100 %, чтобы узор был виден.
    fn add_blot(&mut self, path: &std::path::Path) {
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let saved = paint_core::io::load_image(path)
            .map_err(|e| e.to_string())
            .and_then(|(w, h, rgba)| paint_core::paper::save_blot_rgba(&stem, w as usize, h as usize, &rgba).map_err(|e| e.to_string()));
        match saved {
            Ok(name) => {
                let g = &mut self.brushes[self.brush].grain;
                if g.blot_strength <= 0.0 {
                    g.blot_strength = 1.0;
                }
                g.blot = (name != "渗化").then(|| name.clone());
                self.grain_names = None;
                self.status = trf("已添加渗化图案「{0}」", &[&name]);
            }
            Err(e) => self.status = trf("Картинка не открылась: {0}", &[&e]),
        }
    }

    /// Настройки градиента, как в SAI 2017: форма, цвета, «Обратный», «S-кривая», OK и «Отмена».
    fn gradient_panel(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.grad_opts;
        ui.label(tr("Форма"));
        ui.radio_value(&mut o.circle, false, tr("Прямой"));
        ui.radio_value(&mut o.circle, true, tr("Круг"));
        ui.add_space(4.0);
        ui.label(tr("Цвет"));
        ui.radio_value(&mut o.to_transparent, false, tr("Основной → фоновый"));
        ui.radio_value(&mut o.to_transparent, true, tr("Основной → прозрачность"));
        ui.add_space(4.0);
        ui.checkbox(&mut o.reverse, tr("Обратный"));
        ui.checkbox(&mut o.s_curve, tr("S-кривая"));
        ui.add_space(4.0);
        let editing = self.gradient.is_some();
        ui.horizontal(|ui| {
            if ui.add_enabled(editing, egui::Button::new(keys::hint(tr("Применить (Enter)")))).clicked() {
                self.finish_gradient(true);
            }
            if ui.add_enabled(editing, egui::Button::new(keys::hint(tr("Отмена (Esc)")))).clicked() {
                self.finish_gradient(false);
            }
        });
        if !editing {
            ui.label(egui::RichText::new(tr("Протяните по холсту; концы можно двигать до «Применить».")).small().weak());
        }
    }

    fn layer_rows(
        &mut self,
        ui: &mut egui::Ui,
        path: &mut Vec<usize>,
        depth: usize,
        changed: &mut bool,
    ) {
        let count = match path.as_slice() {
            [] => self.doc.layers.len(),
            p => self
                .doc
                .layer(p)
                .and_then(|l| l.children.as_ref())
                .map_or(0, Vec::len),
        };
        // В списке верхний слой — первым.
        for i in (0..count).rev() {
            path.push(i);
            let Some(layer) = self.doc.layer(path) else {
                path.pop();
                continue;
            };
            let is_folder = layer.children.is_some();
            let has_style = layer.styles.is_some();
            let is_adjust = layer.adjust.is_some();
            let is_sssp = layer.adjust.as_ref().is_some_and(layer_style::sssp_only);
            let (name, visible, clipping) = (layer.name.clone(), layer.visible, layer.clipping);
            let mode = MODES
                .iter()
                .find(|(m, _)| *m == layer.mode)
                .map_or(tr("Обычный"), |(_, n)| tr(n));
            let mode = if is_folder && layer.pass_through {
                tr("Насквозь")
            } else {
                mode
            };
            let active = self.selected == *path;
            // набор из нескольких строк показываем только пока текущий слой в нём: после
            // программной смены `selected` (новая папка, отмена) подсветка снова одна
            let multi = self.layer_sel.len() > 1 && self.layer_sel.iter().any(|p| *p == self.selected);
            let selected = active || (multi && self.layer_sel.iter().any(|p| *p == *path));
            let fid = ui.make_persistent_id(("folder", path.clone()));
            self.layers_ui = Some(ui.id());
            let mut open = ui.data_mut(|d| *d.get_persisted_mut_or(fid, false));
            let (rect, response) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), layer_row_ui::ROW_HEIGHT),
                egui::Sense::click_and_drag(),
            );
            self.layer_rects.push((path.clone(), rect, is_folder));
            let p = ui.painter();
            p.rect_filled(
                rect,
                0.0,
                if selected {
                    sai_ui::select_bg()
                } else {
                    sai_ui::gray(255)
                },
            );
            p.rect_stroke(
                rect.shrink(0.5),
                0.0,
                egui::Stroke::new(
                    1.0_f32,
                    if selected {
                        sai_ui::select_edge()
                    } else {
                        sai_ui::gray(200)
                    },
                ),
            );
            let x0 = rect.left() + 6.0 + depth as f32 * 10.0;
            let eye = Rect::from_min_size(Pos2::new(x0, rect.top() + 4.0), Vec2::splat(sai2_metrics::layer::EYE));
            p.rect_stroke(eye, 0.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
            if visible {
                sai_ui::glyph_or_bmp(p, eye.shrink(2.0), sai_ui::ink(), "eye");
            }
            if is_folder && self.doc.layer(path).is_some_and(|l| l.marked) {
                // отметка папки — уголок в окошке глаза
                let c = eye.right_top();
                p.add(egui::Shape::convex_polygon(vec![c, c + Vec2::new(0.0, 7.0), c + Vec2::new(-7.0, 0.0)], sai_ui::select_edge(), egui::Stroke::NONE));
            }
            let mark = Rect::from_min_size(Pos2::new(x0, rect.top() + 24.0), Vec2::splat(sai2_metrics::layer::EYE));
            p.rect_stroke(mark, 0.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
            if active && !is_folder {
                sai_ui::glyph(p, mark.shrink(3.0), sai_ui::ink(), "pen");
            }
            let thumb =
                Rect::from_min_size(Pos2::new(x0 + 22.0 + if clipping { sai2_metrics::layer::CLIP_INDENT } else { 0.0 }, rect.top() + 6.0), Vec2::splat(sai2_metrics::layer::THUMB));
            if is_folder {
                sai_ui::glyph(p, thumb.shrink(6.0), sai_ui::gray(90), "new_folder");
                // Стрелка нарисована линиями: «▾»/«▸» из шрифта превращались в пустой квадрат.
                let tip = thumb.left_bottom() + Vec2::new(10.0, -7.0);
                let k = 3.5;
                let pts = if open {
                    vec![
                        Pos2::new(tip.x - k, tip.y - k * 0.7),
                        Pos2::new(tip.x + k, tip.y - k * 0.7),
                        Pos2::new(tip.x, tip.y + k * 0.8),
                    ]
                } else {
                    vec![
                        Pos2::new(tip.x - k * 0.7, tip.y - k),
                        Pos2::new(tip.x - k * 0.7, tip.y + k),
                        Pos2::new(tip.x + k * 0.8, tip.y),
                    ]
                };
                p.add(egui::Shape::convex_polygon(pts, sai_ui::ink(), egui::Stroke::NONE));
            } else if is_adjust {
                // слой коррекции: круг наполовину тёмный
                p.rect_filled(thumb, 0.0, Color32::WHITE);
                let c = thumb.center();
                let r = thumb.width() * 0.32;
                p.circle_filled(c, r, Color32::WHITE);
                let half: Vec<Pos2> = (0..=16)
                    .map(|i| {
                        let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 16.0;
                        c + Vec2::new(a.cos(), a.sin()) * r
                    })
                    .collect();
                p.add(egui::Shape::convex_polygon(half, sai_ui::gray(60), egui::Stroke::NONE));
                p.circle_stroke(c, r, egui::Stroke::new(1.0_f32, sai_ui::gray(60)));
                p.rect_stroke(thumb, 0.0, egui::Stroke::new(1.0_f32, sai_ui::gray(190)));
            } else {
                p.rect_filled(thumb, 0.0, Color32::WHITE);
                if !self.thumbs.contains_key(path.as_slice()) {
                    if let Some(img) = layer_thumbnail(&self.doc, path, 36) {
                        let t = ui.ctx().load_texture(format!("thumb-{path:?}"), img, egui::TextureOptions::LINEAR);
                        self.thumbs.insert(path.clone(), t);
                    }
                }
                if let Some(t) = self.thumbs.get(path.as_slice()) {
                    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                    ui.painter().image(t.id(), thumb, uv, Color32::WHITE);
                }
                let p = ui.painter();
                p.rect_stroke(
                    thumb,
                    0.0,
                    egui::Stroke::new(1.0_f32, sai_ui::gray(190)),
                );
            }
            // маска — вторая миниатюра справа от первой
            let layer_thumb = thumb;
            let has_mask = layer_has_mask(&self.doc, path);
            let thumb = if has_mask {
                let mt = Rect::from_min_size(Pos2::new(thumb.right() + 3.0, thumb.top()), thumb.size());
                let key = { let mut k = path.clone(); k.push(usize::MAX); k };
                if !self.thumbs.contains_key(&key) {
                    if let Some(img) = mask_thumbnail(&self.doc, path, 36) {
                        let t = ui.ctx().load_texture(format!("mask-{path:?}"), img, egui::TextureOptions::LINEAR);
                        self.thumbs.insert(key.clone(), t);
                    }
                }
                if let Some(t) = self.thumbs.get(&key) {
                    ui.painter().image(t.id(), mt, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                }
                ui.painter().rect_stroke(mt, 0.0, egui::Stroke::new(1.0_f32, sai_ui::gray(190)));
                mt
            } else {
                thumb
            };
            if clipping {
                p.rect_filled(
                    Rect::from_min_size(
                        Pos2::new(layer_thumb.left() - 3.0, rect.top() + 6.0),
                        Vec2::new(2.0, sai2_metrics::layer::THUMB),
                    ),
                    0.0,
                    Color32::from_rgb(200, 60, 60),
                );
            }
            let tx = thumb.right() + 8.0;
            p.text(
                Pos2::new(tx, rect.top() + 4.0),
                egui::Align2::LEFT_TOP,
                &name,
                egui::FontId::proportional(12.0),
                sai_ui::ink(),
            );
            if is_sssp {
                // параметры этих коррекций C3 сохраняет только SSSP
                p.text(
                    Pos2::new(rect.right() - 4.0, rect.top() + 3.0),
                    egui::Align2::RIGHT_TOP,
                    "sssp",
                    egui::FontId::proportional(9.0),
                    sai_ui::gray(120),
                );
            }
            let prop_rect = layer_row_ui::prop_rect(rect, tx);
            // Непрозрачность во время перетаскивания берём из preview,
            // чтобы полоса и процент обновлялись без пересчёта документа.
            let op = self
                .layer_prop_drag
                .as_ref()
                .filter(|d| d.matches(path))
                .map_or(layer.opacity, |d| d.preview());
            layer_row_ui::draw(p, prop_rect, active, &mode, op);
            if has_style {
                // у слоя есть стиль: «fx» справа внизу
                p.text(rect.right_bottom() - Vec2::new(4.0, 3.0), egui::Align2::RIGHT_BOTTOM, "fx", egui::FontId::proportional(11.0), sai_ui::gray(80));
            }
            if active {
                let prop_resp = ui.interact(
                    prop_rect,
                    ui.id().with(("layer_prop", path.clone())),
                    egui::Sense::click_and_drag(),
                );
                if prop_resp.drag_started() {
                    if let Some(l) = self.doc.layer(path) {
                        let x0 = prop_resp
                            .interact_pointer_pos()
                            .map_or(prop_rect.center().x, |p| p.x);
                        self.layer_prop_drag =
                            Some(layer_row_ui::OpacityDrag::new(path, l.opacity, x0));
                    }
                }
                if prop_resp.dragged() {
                    if let Some(d) = self.layer_prop_drag.as_mut() {
                        if d.matches(path) {
                            let x = prop_resp
                                .interact_pointer_pos()
                                .map_or(prop_rect.center().x, |p| p.x);
                            d.drag_to(x, prop_rect.width());
                            ui.ctx().request_repaint();
                        }
                    }
                }
                if prop_resp.drag_stopped() {
                    let same = self
                        .layer_prop_drag
                        .as_ref()
                        .is_some_and(|d| d.matches(path));
                    if same {
                        let drag = self.layer_prop_drag.take().expect("drag checked above");
                        let mut committed = false;
                        if let Some(l) = self.doc.layer_mut(path) {
                            if let Some(next) = drag.commit(l.opacity) {
                                l.opacity = next;
                                committed = true;
                            }
                        }
                        if committed {
                            self.pending_layer_refresh.push(path.clone());
                        }
                    }
                }
                let popup = ui.make_persistent_id(("layer_mode", path.clone()));
                if prop_resp.clicked() {
                    ui.memory_mut(|m| m.toggle_popup(popup));
                }
                let mut mode_picked = false;
                egui::popup_below_widget(ui, popup, &prop_resp, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                    ui.set_min_width(150.0);
                    let Some(layer) = self.doc.layer_mut(path) else { return };
                    let current = layer.mode;
                    for (mode, name) in MODES {
                        if ui.selectable_label(current == mode, tr(name)).clicked() {
                            layer.mode = mode;
                            mode_picked = true;
                            ui.close_menu();
                        }
                    }
                });
                if mode_picked {
                    self.pending_layer_refresh.push(path.clone());
                }
            }
            if response.clicked() {
                let at = response.interact_pointer_pos().unwrap_or_default();
                if eye.contains(at) && is_folder && ui.input(|i| i.modifiers.command) {
                    // Ctrl + щелчок по глазу папки — отметка для команд видимости (как в SAI)
                    if let Some(l) = self.doc.layer_mut(path) {
                        l.marked = !l.marked;
                    }
                } else if eye.contains(at) {
                    let mut toggled = false;
                    if let Some(l) = self.doc.layer_mut(path) {
                        l.visible = !l.visible;
                        toggled = true;
                    }
                    if toggled {
                        self.pending_layer_refresh.push(path.clone());
                    }
                } else if !is_folder && thumb.contains(at) && ui.input(|i| i.modifiers.command) {
                    let m = ui.input(|i| i.modifiers);
                    self.select_by_opacity(&path.to_vec(), Combine::from_modifiers(m.shift, m.alt));
                } else if is_folder && thumb.contains(at) {
                    open = !open;
                    ui.data_mut(|d| d.insert_persisted(fid, open));
                } else {
                    if self.transform.is_some() {
                        self.finish_transform(true);
                    }
                    if self.filter.is_some() {
                        self.finish_filter(true);
                    }
                    let mods = ui.input(|i| i.modifiers);
                    self.select_layer_row(path, mods);
                    // щелчок по миниатюре маски — рисовать в маске, по остальному — в слое
                    self.mask_edit = has_mask && thumb.contains(at);
                }
            }
            if active && has_mask {
                let active_thumb = if self.mask_edit { thumb } else { layer_thumb };
                ui.painter().rect_stroke(active_thumb.expand(1.0), 0.0, egui::Stroke::new(2.0_f32, sai_ui::select_edge()));
            }
            if response.drag_started() {
                let at = response.interact_pointer_pos().unwrap_or_default();
                if !eye.contains(at) && !(active && prop_rect.contains(at)) {
                    self.layer_drag = Some(LayerDrag { path: path.clone(), width: rect.width() });
                }
            }
            // Схваченный слой (и всё внутри схваченной папки) бледнеет на старом месте.
            if self.layer_drag.as_ref().is_some_and(|d| path.starts_with(&d.path)) {
                let p = ui.painter();
                p.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(236, 236, 240, 190));
                if self.layer_drag.as_ref().is_some_and(|d| d.path == *path) {
                    sai_ui::dashed_rect(p, rect.shrink(1.0), egui::Stroke::new(1.0_f32, sai_ui::select_edge()));
                }
            }
            if response.double_clicked() && is_folder {
                open = !open;
                ui.data_mut(|d| d.insert_persisted(fid, open));
            } else if response.double_clicked() {
                let at = response.interact_pointer_pos().unwrap_or_default();
                if is_adjust && layer_thumb.contains(at) {
                    // двойной щелчок по миниатюре слоя коррекции — его параметры
                    self.selected = path.clone();
                    self.show_style = true;
                } else if self.opts.dbl_props {
                    // двойной щелчок по остальному — «Свойства слоя» (имя), как в SAI
                    self.layer_props = self.doc.layer(path).map(|l| (path.clone(), l.name.clone()));
                }
            }
            if is_folder && open {
                self.layer_rows(ui, path, depth + 1, changed);
            }
            path.pop();
        }
    }

    /// Навигатор: уменьшенный холст из тех же текстур, что и на экране, и рамка видимой части.
    /// Навигатор, как в SAI 2 (сверено на настоящей Windows): весь холст на сером поле, рамка вида
    /// тёмной линией с чёрточкой от середины к верхнему краю (поворачивается с видом); протяжка из
    /// любой точки двигает вид на столько же, щелчок ничего не делает.
    fn navigator(&mut self, ui: &mut egui::Ui) {
        let (rect, response) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), 150.0),
            egui::Sense::click_and_drag(),
        );
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 0.0, sai_ui::gray(255));
        let inner = rect.shrink(2.0);
        p.rect_filled(inner, 0.0, sai_ui::gray(176));
        // 2px внутренний отступ между рамкой и самим preview
        let view = inner.shrink(2.0);
        let (w, h) = (self.doc.width as f32, self.doc.height as f32);
        let k = (view.width() / w).min(view.height() / h);
        let origin = view.center() - Vec2::new(w, h) * k / 2.0;
        let canvas = Rect::from_min_size(origin, Vec2::new(w, h) * k);
        p.rect_filled(canvas, 0.0, Color32::WHITE);
        self.update_nav(ui.ctx(), k * self.ppp);
        if let Some((_, _, _, tex)) = &self.nav {
            p.image(tex.id(), canvas, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }
        if self.view.is_positive() {
            // углы вида на холсте (с поворотом и зеркалом) → навигатор
            let xf = ViewXf::new(self.view, self.zoom, self.offset, self.view_angle, self.view_flip);
            let v = self.view;
            let nav = |q: Pos2| origin + xf.to_canvas(q) * k;
            let corners = [v.left_top(), v.right_top(), v.right_bottom(), v.left_bottom()].map(nav);
            let frame = egui::Stroke::new(1.0_f32, sai_ui::gray(90));
            p.add(egui::Shape::closed_line(corners.to_vec(), frame));
            let top = Pos2::new(v.center().x, v.top());
            p.line_segment([nav(v.center()), nav(top)], frame);
        }
        if response.dragged() {
            let d = response.drag_delta() / k;
            if d != Vec2::ZERO {
                self.offset += d;
            }
        }
        p.rect_stroke(rect.shrink(0.5), 0.0, egui::Stroke::new(1.0_f32, sai_ui::outline()));
    }

    /// Пересчитать миниатюру навигатора: целиком (сменились масштаб или холст) или только места
    /// изменённых плиток. Точка миниатюры — среднее точек холста под ней.
    fn update_nav(&mut self, ctx: &egui::Context, kp: f32) {
        let (w, h) = (self.doc.width as usize, self.doc.height as usize);
        let size = [((w as f32 * kp).round() as usize).max(1), ((h as f32 * kp).round() as usize).max(1)];
        let fresh = self.nav.as_ref().is_none_or(|n| (n.0 - kp).abs() > 1e-4 || n.1 != size);
        if !fresh && self.nav_dirty.is_empty() {
            return;
        }
        let (sx, sy) = (w as f32 / size[0] as f32, h as f32 / size[1] as f32);
        let mut img = if fresh { vec![Color32::TRANSPARENT; size[0] * size[1]] } else { self.nav.as_ref().map(|n| n.2.clone()).unwrap_or_default() };
        // какие точки миниатюры пересчитать
        let mut spans: Vec<(usize, usize, usize, usize)> = Vec::new();
        if fresh {
            spans.push((0, 0, size[0], size[1]));
        } else {
            for &(tx, ty) in &self.nav_dirty {
                let (x0, y0) = ((tx * TILE) as f32 / sx, (ty * TILE) as f32 / sy);
                let (x1, y1) = (((tx + 1) * TILE) as f32 / sx, ((ty + 1) * TILE) as f32 / sy);
                spans.push((x0.floor().max(0.0) as usize, y0.floor().max(0.0) as usize, (x1.ceil() as usize).min(size[0]), (y1.ceil() as usize).min(size[1])));
            }
        }
        self.nav_dirty.clear();
        let display = &self.display;
        let (level, span) = (self.disp_level, DT << self.disp_level);
        let px = |x: usize, y: usize| -> [u32; 4] {
            let (dx, dy) = ((x as i32) / span, (y as i32) / span);
            display.get(&(dx, dy)).map_or([0; 4], |t| {
                let c = t.pixels[((((y as i32) % span) >> level) * DT + (((x as i32) % span) >> level)) as usize];
                [c.r() as u32, c.g() as u32, c.b() as u32, c.a() as u32]
            })
        };
        for (u0, v0, u1, v1) in spans {
            for v in v0..v1 {
                let (ya, yb) = ((v as f32 * sy) as usize, (((v + 1) as f32 * sy).ceil() as usize).min(h).max((v as f32 * sy) as usize + 1));
                for u in u0..u1 {
                    let (xa, xb) = ((u as f32 * sx) as usize, (((u + 1) as f32 * sx).ceil() as usize).min(w).max((u as f32 * sx) as usize + 1));
                    // при сильном уменьшении — не больше 8×8 проб на точку
                    let (stx, sty) = ((xb - xa).div_ceil(8).max(1), (yb - ya).div_ceil(8).max(1));
                    let (mut acc, mut n) = ([0u32; 4], 0u32);
                    for y in (ya..yb).step_by(sty) {
                        for x in (xa..xb).step_by(stx) {
                            let c = px(x, y);
                            for i in 0..4 {
                                acc[i] += c[i];
                            }
                            n += 1;
                        }
                    }
                    let n = n.max(1);
                    img[v * size[0] + u] = Color32::from_rgba_premultiplied((acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8, (acc[3] / n) as u8);
                }
            }
        }
        let image = egui::ColorImage { size, pixels: img.clone() };
        match self.nav.as_mut() {
            Some(n) if !fresh => {
                n.3.set(image, egui::TextureOptions::LINEAR);
                n.2 = img;
            }
            _ => {
                let tex = ctx.load_texture("navigator", image, egui::TextureOptions::LINEAR);
                self.nav = Some((kp, size, img, tex));
            }
        }
    }

    /// Колонка навигатора и слоёв: `nav` и `layers` — какие её части рисовать.
    fn right_panel(&mut self, ui: &mut egui::Ui, nav: bool, layers: bool) {
        let mut changed = false;
        let show_nav = nav;
        if show_nav {
            self.navigator(ui);
            // В SAI 2 под навигатором заметный воздух: 3× обычный межстрочный зазор.
            ui.add_space(6.0);
        }
        let lw = sai_ui::label_w(ui, 44.0, &[tr("Масштаб"), tr("Угол")]);
        let lw_fx = sai_ui::label_w(
            ui,
            lw + 10.0,
            &[tr("   Спецэффект"), tr("   Ширина"), tr("   Сила"), tr("   Порог"), tr("   Бумага"), tr("   МасштабБумаги")],
        ) - 10.0;
        let b = Vec2::splat(sai2_metrics::layer::LOCK_BTN);
        if show_nav {
        // как навигатор SAI: подпись и значение над линией с треугольным бегунком
        let wn = ui.available_width() - 3.0 * 20.0 - 4.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let mut z = self.zoom.ln();
            let text = format!("{:.0}%", self.zoom * self.ppp * 100.0);
            if sai_ui::nav_slider(ui, tr("Масштаб"), &mut z, 0.02f32.ln(), 32f32.ln(), text, wn).changed() {
                self.set_zoom(z.exp());
            }
            if sai_ui::icon_button_dark(ui, b, false, true, tr("Уменьшить"), |p, r, c| {
                sai_ui::glyph(p, r, c, "minus")
            })
            .clicked()
            {
                self.set_zoom(self.zoom / 1.25);
            }
            if sai_ui::icon_button_dark(ui, b, false, true, tr("Увеличить"), |p, r, c| {
                sai_ui::glyph(p, r, c, "plus")
            })
            .clicked()
            {
                self.set_zoom(self.zoom * 1.25);
            }
            if sai_ui::icon_button_dark(ui, b, false, true, "100%", |p, r, c| {
                sai_ui::glyph(p, r, c, "reset")
            })
            .clicked()
            {
                self.set_zoom(1.0 / self.ppp);
            }
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let mut a = self.view_angle.to_degrees();
            let text = format!("{a:+.0}°");
            if sai_ui::nav_slider(ui, tr("Угол"), &mut a, -180.0, 180.0, text, wn).changed() {
                self.view_angle = a.round().to_radians();
            }
            for (g, tip, step) in [("ccw", tr("Повернуть вид против часовой"), -15.0), ("cw", tr("Повернуть вид по часовой"), 15.0), ("reset", tr("Сбросить угол вида"), 0.0)] {
                if sai_ui::icon_button_dark(ui, b, false, true, tip, |p, r, c| sai_ui::glyph(p, r, c, g)).clicked() {
                    self.rotate_view(step);
                }
            }
        });
        ui.add_space(3.0);
        }
        if !layers {
            return;
        }
        if sai_ui::section_open(ui, "sec_special_effect", tr("Спецэффект")) {
            let mut special_changed = false;
            special_changed |= self.effect_panel(ui, lw_fx);
            special_changed |= self.additional_panel(ui, lw_fx);
            if special_changed {
                self.pending_layer_refresh.push(self.selected.clone());
            }
        }
        let lw2 = sai_ui::label_w(ui, 46.0, &[tr("Замок")]);
        let path = self.selected.clone();
        let mut props_render_changed = false;
        if let Some(layer) = self.doc.layer_mut(&path) {
            sai_ui::row(ui, tr("Замок"), lw2, true, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if sai_ui::icon_button(
                    ui,
                    b,
                    layer.preserve_opacity,
                    true,
                    tr("Сохранять непрозрачность"),
                    |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "lock_alpha"),
                )
                .clicked()
                {
                    layer.preserve_opacity = !layer.preserve_opacity;
                }
                for (g, tip, which) in [
                    ("lock_paint", tr("Запрет рисования"), 0),
                    ("move", tr("Запрет перемещения"), 1),
                    ("lock_all", tr("Запрет всего"), 2),
                ] {
                    let on = [layer.lock_paint, layer.lock_move, layer.lock_all][which];
                    if sai_ui::icon_button(ui, b, on, true, tip, |p, r, c| sai_ui::glyph_or_bmp(p, r, c, g)).clicked() {
                        match which {
                            0 => layer.lock_paint = !on,
                            1 => layer.lock_move = !on,
                            _ => layer.lock_all = !on,
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if sai_ui::check(ui, &mut layer.clipping, tr("Прикрепление")).changed() {
                    props_render_changed = true;
                }
                if ui.radio(layer.selection_source, tr("Источник выбора")).on_hover_text(tr("Палочка и заливка берут цвет со всех слоёв-источников")).clicked() {
                    layer.selection_source = !layer.selection_source;
                }
            });
            if layer.children.is_some() && ui.checkbox(&mut layer.pass_through, tr("Насквозь (папка)")).changed() {
                props_render_changed = true;
            }
        }
        if props_render_changed {
            self.pending_layer_refresh.push(path);
        }
        ui.add_space(3.0);
        // Большой белый квадрат панели слоёв: кнопки живут внутри него, без собственных
        // квадратных подложек — как верхняя область слоёв в SAI 2.
        egui::Frame::none()
            .fill(Color32::WHITE)
            .stroke(egui::Stroke::new(1.0_f32, sai_ui::border()))
            .inner_margin(2.0)
            .show(ui, |ui| {
        let b2 = Vec2::splat(22.0);
        ui.horizontal(|ui| {
            let gap = ((ui.available_width() - 5.0 * b2.x) / 4.0).max(2.0);
            ui.spacing_mut().item_spacing.x = gap;
            if sai_ui::icon_button_flat(ui, b2, false, true, tr("Новый слой"), |p, r, c| {
                sai_ui::glyph_or_bmp(p, r, c, "new_layer")
            })
            .clicked()
            {
                self.add_layer(false);
            }
            if sai_ui::icon_button_flat(ui, b2, false, true, tr("Новый слой контура"), |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "new_linework")).clicked() {
                self.add_linework_layer();
            }
            if sai_ui::icon_button_flat(ui, b2, false, true, tr("Новая папка"), |p, r, c| {
                sai_ui::glyph_or_bmp(p, r, c, "new_folder")
            })
            .clicked()
            {
                self.add_layer(true);
            }
            // как в SAI: кнопка раскрывает выбор числа точек схода
            let persp = self.ruler.visible && matches!(self.ruler.kind, ruler::Kind::Perspective(_));
            let resp = sai_ui::icon_button_flat(ui, b2, persp, true, tr("Линейка перспективы"), |p, r, c| sai_ui::glyph(p, r, c, "ruler"));
            let popup = ui.make_persistent_id("persp_popup");
            if resp.clicked() {
                ui.memory_mut(|m| m.toggle_popup(popup));
            }
            egui::popup_below_widget(ui, popup, &resp, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                ui.set_min_width(170.0);
                for n in 1..=3u8 {
                    let label = match n {
                        1 => tr("Перспектива: 1 точка"),
                        2 => tr("Перспектива: 2 точки"),
                        _ => tr("Перспектива: 3 точки"),
                    };
                    if ui.selectable_label(persp && self.ruler.kind == ruler::Kind::Perspective(n), label).clicked() {
                        self.show_perspective(n);
                    }
                }
                if persp && ui.button(tr("Спрятать линейку")).clicked() {
                    self.ruler.visible = false;
                }
            });
            let masked = self.doc.layer(&self.selected).is_some_and(|l| l.mask.is_some());
            if sai_ui::icon_button_flat(ui, b2, false, !masked, tr("Новая маска слоя"), |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "mask")).clicked() {
                self.mask_command(0);
            }
        });
        ui.horizontal(|ui| {
            let gap = ((ui.available_width() - 5.0 * b2.x) / 4.0).max(2.0);
            ui.spacing_mut().item_spacing.x = gap;
            for (g, tip, action) in [
                ("down", &keys::hint(tr("Перенести на нижний (F)")), LayerAction::Transfer),
                ("merge", &keys::hint(tr("Слить с нижним (Ctrl+E)")), LayerAction::Merge),
                ("clear", &keys::hint(tr("Очистить слой (Delete)")), LayerAction::Clear),
                ("delete", &tr("Удалить слой").to_string(), LayerAction::Delete),
            ] {
                if sai_ui::icon_button_flat(ui, b2, false, true, tip, |p, r, c| sai_ui::glyph_or_bmp(p, r, c, g)).clicked() {
                    self.layer_action(action);
                }
            }
            // пятая кнопка ряда — вход в «Настройки холста» (бумага слоя), как на макете
            if sai_ui::icon_button_flat(ui, b2, self.show_canvas_settings, true, tr("Настройки холста"), |p, r, c| sai_ui::glyph_or_bmp(p, r, c, "params")).clicked() {
                if self.show_canvas_settings {
                    self.show_canvas_settings = false;
                } else {
                    self.open_canvas_settings();
                }
            }
        });
            });
        egui::Frame::none()
            .fill(sai_ui::field())
            .stroke(egui::Stroke::new(1.0_f32, sai_ui::border()))
            .inner_margin(2.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("layer_list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        // текущий слой сменили программно (новый слой, вставка, отмена) —
                        // старый набор больше не показываем
                        if !self.layer_sel.iter().any(|p| *p == self.selected) {
                            self.layer_sel = vec![self.selected.clone()];
                            self.layer_anchor = Some(self.selected.clone());
                        }
                        let mut path = Vec::new();
                        // прошлый кадр знает все видимые строки (с раскрытыми папками) —
                        // по нему Shift считает диапазон, пока текущий кадр ещё не дошёл до низа
                        self.layer_order_last = self.layer_rects.iter().map(|(p, _, _)| p.clone()).collect();
                        self.layer_rects.clear();
                        self.layer_rows(ui, &mut path, 0, &mut changed);
                        changed |= self.layer_drop(ui);
                    });
            });
        if changed {
            // Структурные правки (порядок слоёв и т. п.) — один общий пересчёт в конце кадра.
            self.dirty = true;
            self.pending_refresh_all = true;
        }
    }

    /// Куда упадёт перетаскиваемый слой: стопка и место в ней (как в `move_layer_to`) и вид
    /// подсказки. Верх строки — над слоем, низ — под ним, середина папки — внутрь папки (наверх).
    /// Выше первой строки — на самый верх, ниже последней — в самый низ. `None` — бросить некуда
    /// (в саму себя или на то же место).
    fn layer_drop_target(&self, at: Pos2, list: Rect) -> Option<(Vec<usize>, usize, DropMark)> {
        let from = &self.layer_drag.as_ref()?.path;
        let (first, last) = (self.layer_rects.first()?, self.layer_rects.last()?);
        let found = self.layer_rects.iter().find(|(_, r, _)| r.y_range().contains(at.y));
        let (parent, index, mark) = match found {
            Some((path, rect, folder)) => {
                let (i, parent) = path.split_last()?;
                let t = (at.y - rect.top()) / rect.height();
                if *folder && (0.25..0.75).contains(&t) && !path.starts_with(from) {
                    let n = self.doc.layer(path)?.children.as_ref()?.len();
                    (path.clone(), n, DropMark::Into(*rect))
                } else if t < 0.5 {
                    (parent.to_vec(), i + 1, DropMark::Line(rect.left(), rect.right(), rect.top()))
                } else {
                    (parent.to_vec(), *i, DropMark::Line(rect.left(), rect.right(), rect.bottom()))
                }
            }
            None if at.y < first.1.top() && at.y > list.top() - 30.0 => {
                let r = first.1;
                (Vec::new(), self.doc.layers.len(), DropMark::Line(r.left(), r.right(), r.top()))
            }
            None if at.y > last.1.bottom() && at.y < list.bottom() + 30.0 => {
                let r = last.1;
                (Vec::new(), 0, DropMark::Line(list.left() + 1.0, list.right() - 1.0, r.bottom()))
            }
            None => return None,
        };
        let (fi, fp) = from.split_last()?;
        if parent.starts_with(from) || (parent == fp && (index == *fi || index == fi + 1)) {
            return None;
        }
        Some((parent, index, mark))
    }

    /// Перетаскивание слоя в списке: схваченная строка бледнеет, её копия едет за курсором,
    /// место вставки — полоса с засечками или подсвеченная папка; у краёв список прокручивается;
    /// Esc отменяет. Перенос — при отпускании.
    fn layer_drop(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(drag) = self.layer_drag.as_ref() else { return false };
        let from = drag.path.clone();
        let (pos, released, esc) =
            ui.input(|i| (i.pointer.interact_pos(), !i.pointer.primary_down(), i.key_pressed(egui::Key::Escape)));
        if esc {
            self.layer_drag = None;
            return false;
        }
        let list = ui.clip_rect();
        let target = pos.and_then(|p| self.layer_drop_target(p, list));
        if !released {
            if let Some(p) = pos {
                // прокрутка у краёв списка
                let edge = 24.0;
                let dy = if p.y < list.top() + edge { 6.0 } else if p.y > list.bottom() - edge { -6.0 } else { 0.0 };
                if dy != 0.0 && list.x_range().contains(p.x) {
                    ui.scroll_with_delta(Vec2::new(0.0, dy));
                }
            }
            match &target {
                &Some((_, _, DropMark::Line(x0, x1, y))) => {
                    let p = ui.painter();
                    let ink = DROP_INK;
                    p.rect_filled(Rect::from_min_max(Pos2::new(x0 + 2.0, y - 1.5), Pos2::new(x1 - 2.0, y + 1.5)), 1.0, ink);
                    for (x, dir) in [(x0 + 1.0, 1.0f32), (x1 - 1.0, -1.0)] {
                        p.add(egui::Shape::convex_polygon(
                            vec![Pos2::new(x, y - 5.0), Pos2::new(x + 6.0 * dir, y), Pos2::new(x, y + 5.0)],
                            ink,
                            egui::Stroke::NONE,
                        ));
                    }
                }
                Some((_, _, DropMark::Into(r))) => {
                    let p = ui.painter();
                    p.rect_filled(*r, 0.0, sai_ui::select_bg().gamma_multiply(0.35));
                    p.rect_stroke(r.shrink(1.0), 2.0, egui::Stroke::new(2.0_f32, DROP_INK));
                }
                None => {}
            }
            ui.ctx().set_cursor_icon(if target.is_some() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::NoDrop });
            if let Some(p) = pos {
                self.layer_ghost(ui, p);
            }
            ui.ctx().request_repaint();
            return false;
        }
        self.layer_drag = None;
        let Some((parent, index, mark)) = target else { return false };
        if matches!(mark, DropMark::Into(_)) {
            // папку, в которую положили слой, раскрываем — чтобы было видно, куда он ушёл
            let fid = ui.make_persistent_id(("folder", parent.clone()));
            ui.data_mut(|d| d.insert_persisted(fid, true));
        }
        if self.transform.is_some() {
            self.finish_transform(true);
        }
        if self.filter.is_some() {
            self.finish_filter(true);
        }
        match self.doc.move_layer_to(&from, &parent, index) {
            Some((path, _)) => {
                self.selected = path;
                self.thumbs.clear();
                true
            }
            None => false,
        }
    }

    /// Ярлык схваченного слоя у курсора: миниатюра и имя, поверх всего окна. Сдвинут вправо-
    /// вниз от курсора, чтобы не закрывать строку под ним и подсказку, куда упадёт слой.
    fn layer_ghost(&self, ui: &egui::Ui, at: Pos2) {
        let Some(d) = &self.layer_drag else { return };
        let Some(layer) = self.doc.layer(&d.path) else { return };
        let font = egui::FontId::proportional(12.0);
        let name_w = ui.fonts(|f| f.layout_no_wrap(layer.name.clone(), font.clone(), sai_ui::ink()).size().x);
        let w = (24.0 + 6.0 + name_w + 8.0).min(d.width);
        let rect = Rect::from_min_size(at + Vec2::new(14.0, 12.0), Vec2::new(w, 28.0));
        let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("layer_ghost")));
        p.rect_filled(rect.translate(Vec2::new(2.0, 2.0)), 3.0, Color32::from_black_alpha(45));
        p.rect_filled(rect, 3.0, Color32::from_rgba_unmultiplied(232, 232, 252, 235));
        p.rect_stroke(rect.shrink(0.5), 3.0, egui::Stroke::new(1.5_f32, DROP_INK));
        let thumb = Rect::from_min_size(rect.min + Vec2::new(3.0, 2.0), Vec2::splat(24.0));
        if layer.children.is_some() {
            sai_ui::glyph(&p, thumb.shrink(3.0), sai_ui::gray(90), "new_folder");
        } else if layer.adjust.is_some() {
            // слой коррекции: круг наполовину тёмный
            let c = thumb.center();
            let r = thumb.width() * 0.38;
            p.circle_filled(c, r, Color32::WHITE);
            let half: Vec<Pos2> = (0..=16).map(|i| {
                let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 16.0;
                c + Vec2::new(a.cos(), a.sin()) * r
            }).collect();
            p.add(egui::Shape::convex_polygon(half, sai_ui::gray(60), egui::Stroke::NONE));
            p.circle_stroke(c, r, egui::Stroke::new(1.0_f32, sai_ui::gray(60)));
        } else {
            p.rect_filled(thumb, 0.0, Color32::WHITE);
            if let Some(t) = self.thumbs.get(d.path.as_slice()) {
                p.image(t.id(), thumb, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            }
            p.rect_stroke(thumb, 0.0, egui::Stroke::new(1.0_f32, sai_ui::gray(170)));
        }
        let mut clip = Rect::from_min_max(Pos2::new(thumb.right() + 6.0, rect.top()), rect.max - Vec2::new(4.0, 0.0));
        if layer.styles.is_some() {
            // у слоя есть стиль
            p.text(Pos2::new(clip.right(), rect.center().y), egui::Align2::RIGHT_CENTER, "fx", font.clone(), sai_ui::gray(90));
            clip.max.x -= 16.0;
        }
        p.with_clip_rect(clip).text(Pos2::new(clip.left(), rect.center().y), egui::Align2::LEFT_CENTER, &layer.name, font, sai_ui::ink());
    }

    /// Эффект выбранного слоя: кайма (ширина, сила) или двухцветный (порог). Как в SAI — только у
    /// обычных слоёв; значения по умолчанию как у SAI.
    fn effect_panel(&mut self, ui: &mut egui::Ui, lw: f32) -> bool {
        use paint_core::effects::Effect;
        let mut changed = false;
        let path = self.selected.clone();
        let Some(layer) = self.doc.layer_mut(&path) else { return false };
        let enabled = layer.children.is_none();
        let current = match &layer.effect {
            None => tr("[ Нет ]"),
            Some(Effect::Fringe { .. }) => tr("Кайма"),
            Some(Effect::Binary { .. }) => tr("Двухцветный"),
        };
        ui.separator();
        sai_ui::row(ui, tr("   Спецэффект"), lw + 10.0, enabled, |ui| {
            egui::ComboBox::from_id_salt("effect").selected_text(current).width(100.0).show_ui(ui, |ui| {
                let choices = [
                    (tr("[ Нет ]"), None),
                    (tr("Кайма"), Some(Effect::Fringe { kind: *b"watr", width: 2, strength: 100 })),
                    (tr("Двухцветный"), Some(Effect::Binary { threshold: 50, rest: 0 })),
                ];
                for (name, e) in choices {
                    if ui.selectable_label(current == name, name).clicked() && current != name {
                        layer.effect = e;
                        changed = true;
                    }
                }
            });
        });
        // Как и у бумаги: без выбранного эффекта поля остаются на месте, но серые.
        let has = layer.effect.is_some();
        let binary = matches!(&layer.effect, Some(Effect::Binary { .. }));
        let mut width = 1u16;
        let mut strength = 0u16;
        let mut threshold = 50u16;
        match &layer.effect {
            Some(Effect::Fringe { width: w, strength: s, .. }) => {
                width = *w;
                strength = *s;
            }
            Some(Effect::Binary { threshold: t, .. }) => threshold = *t,
            None => {}
        }
        let w = ui.available_width() - lw - 18.0;
        let first_label = if binary { tr("   Порог") } else { tr("   Ширина") };
        let first_on = enabled && has;
        sai_ui::row(ui, first_label, lw + 10.0, first_on, |ui| {
            let mut v = if binary { threshold as f32 } else { width as f32 };
            let text = if binary { format!("{}", threshold) } else { format!("{}", width) };
            let (lo, hi) = if binary { (0.0, 100.0) } else { (1.0, 15.0) };
            if sai_ui::bar(ui, &mut v, lo, hi, text, w, first_on).changed() {
                if binary {
                    threshold = v.round().clamp(0.0, 100.0) as u16;
                } else {
                    width = v.round().clamp(1.0, 15.0) as u16;
                }
                changed = true;
            }
        });
        let second_on = enabled && has && !binary;
        sai_ui::row(ui, tr("   Сила"), lw + 10.0, second_on, |ui| {
            let mut v = strength as f32;
            if sai_ui::bar(ui, &mut v, 0.0, 100.0, format!("{}", strength), w, second_on).changed() {
                strength = v.round().clamp(0.0, 100.0) as u16;
                changed = true;
            }
        });
        if has {
            if let Some(e) = layer.effect.as_mut() {
                match e {
                    Effect::Fringe { width: w0, strength: s0, .. } => {
                        if *w0 != width {
                            *w0 = width;
                        }
                        if *s0 != strength {
                            *s0 = strength;
                        }
                    }
                    Effect::Binary { threshold: t0, .. } => {
                        if *t0 != threshold {
                            *t0 = threshold;
                        }
                    }
                }
            }
        }
        changed
    }

    /// «Дополнительно»: обводка слоя как постоянный эффект (не разовый фильтр). Толщина,
    /// положение (внутри/по центру/снаружи) и цвет; считается при каждом сведении плитки.
    fn additional_panel(&mut self, ui: &mut egui::Ui, lw: f32) -> bool {
        use paint_core::style::{Paint, Stroke, StrokePos};
        let mut changed = false;
        let path = self.selected.clone();
        let Some(layer) = self.doc.layer_mut(&path) else { return false };
        let enabled = layer.children.is_none() && layer.vector.is_none() && layer.scene3d.is_none();
        let has = layer.styles.as_deref().is_some_and(|s| s.stroke.is_some());
        let current = if has { tr("Обводка") } else { tr("[ Нет ]") };
        ui.separator();
        sai_ui::row(ui, tr("   Дополнительно"), lw + 10.0, enabled, |ui| {
            egui::ComboBox::from_id_salt("additional_effect").selected_text(current).width(ui.available_width()).show_ui(ui, |ui| {
                let choices = [(tr("[ Нет ]"), false), (tr("Обводка"), true)];
                for (name, on) in choices {
                    if ui.selectable_label(has == on, name).clicked() && has != on {
                        if on {
                            let st = layer.styles.get_or_insert_with(Default::default);
                            st.stroke = Some(Stroke { size: 3, position: StrokePos::Outside, paint: Paint { color: [0, 0, 0], opacity: 100 } });
                        } else if let Some(st) = layer.styles.as_mut() {
                            st.stroke = None;
                            if st.is_empty() {
                                layer.styles = None;
                            }
                        }
                        changed = true;
                    }
                }
            });
        });
        if !enabled || !has {
            return changed;
        }
        let Some(st) = layer.styles.as_mut().and_then(|s| s.stroke.as_mut()) else { return changed };
        let w = ui.available_width() - lw - 18.0;
        sai_ui::row(ui, tr("   Толщина"), lw + 10.0, true, |ui| {
            let mut v = st.size as f32;
            if sai_ui::bar(ui, &mut v, 1.0, 128.0, format!("{}", st.size), w, true).changed() {
                st.size = v.round().clamp(1.0, 128.0) as u16;
                changed = true;
            }
        });
        sai_ui::row(ui, tr("   Положение"), lw + 10.0, true, |ui| {
            let name = match st.position {
                StrokePos::Inside => tr("Внутри"),
                StrokePos::Center => tr("По центру"),
                StrokePos::Outside => tr("Снаружи"),
            };
            egui::ComboBox::from_id_salt("additional_position").selected_text(name).width(ui.available_width()).show_ui(ui, |ui| {
                for (p, label) in [(StrokePos::Inside, tr("Внутри")), (StrokePos::Center, tr("По центру")), (StrokePos::Outside, tr("Снаружи"))] {
                    if ui.selectable_label(st.position == p, label).clicked() && st.position != p {
                        st.position = p;
                        changed = true;
                    }
                }
            });
        });
        let mut opacity = st.paint.opacity as f32;
        let (cc, cb) = sai_ui::row_color_bar(ui, lw + 10.0, &mut st.paint.color, &mut opacity, 0.0, 100.0, format!("{}", st.paint.opacity), true);
        if cb {
            st.paint.opacity = opacity.round().clamp(0.0, 100.0) as u8;
            changed = true;
        }
        changed |= cc;
        changed
    }

    /// За что возьмёт линейку Ctrl + нажатие в точке экрана `pointer`.
    fn ruler_grip(&self, pointer: Option<Pos2>, rect: Rect) -> Option<ruler::Grip> {
        let pos = pointer?;
        let c = ViewXf::new(rect, self.zoom, self.offset, self.view_angle, self.view_flip).to_canvas(pos);
        self.ruler.hit([c.x, c.y], self.zoom)
    }

    /// Линейка поверх холста, как у образца: прямая — полупрозрачная бирюзовая полоса по одну
    /// сторону линии с осью-крестиком; эллипс — кольцо внутрь от линии и крестик в центре; с
    /// зажатым Ctrl у эллипса видна рамка с ручками.
    fn draw_ruler(&self, painter: &egui::Painter, xf: ViewXf, ctrl: bool) {
        let r = &self.ruler;
        if !r.visible || !r.placed {
            return;
        }
        // Цвета подобраны по снимку образца: на белом полоса (164, 230, 220), кромка
        // (210, 243, 238). Задаются предумноженными: так их смешивает egui.
        let (band, edge) = if r.ignore {
            (Color32::from_rgba_premultiplied(12, 45, 40, 60), Color32::from_rgba_premultiplied(6, 22, 20, 30))
        } else {
            (Color32::from_rgba_premultiplied(24, 90, 80, 115), Color32::from_rgba_premultiplied(10, 43, 38, 55))
        };
        let ink = Color32::from_rgb(40, 190, 165);
        let s = |p: [f32; 2]| xf.to_screen(Vec2::new(p[0], p[1]));
        let cross = |c: Pos2| {
            for d in [Vec2::new(8.0, 0.0), Vec2::new(0.0, 8.0)] {
                painter.line_segment([c - d, c + d], egui::Stroke::new(1.0_f32, ink));
            }
        };
        // через курсор — линия, по которой пойдёт штрих у линеек «от начала»
        let hover = painter.ctx().input(|i| i.pointer.hover_pos()).filter(|m| painter.clip_rect().contains(*m));
        let guide = Color32::from_rgba_premultiplied(30, 120, 105, 160).gamma_multiply(if r.ignore { 0.4 } else { 1.0 });
        let far = painter.clip_rect().size().length() * 2.0;
        match r.kind {
            ruler::Kind::Parallel | ruler::Kind::Radial => {
                if let Some(m) = hover {
                    let mc = xf.to_canvas(m);
                    let to = if r.kind == ruler::Kind::Parallel { [mc.x + r.angle.cos() * 10.0, mc.y + r.angle.sin() * 10.0] } else { r.vp[0] };
                    let d = (s(to) - m).normalized();
                    painter.line_segment([m - d * far, m + d * far], egui::Stroke::new(1.0_f32, guide));
                }
            }
            ruler::Kind::Concentric => {
                if let Some(m) = hover {
                    let mc = xf.to_canvas(m);
                    let k = r.ellipse_scale([mc.x, mc.y]);
                    let (sn, cs) = r.tilt.sin_cos();
                    let pts: Vec<Pos2> = (0..96).map(|i| {
                        let (st, ct) = (i as f32 / 96.0 * std::f32::consts::TAU).sin_cos();
                        let l = [r.rx * k * ct, r.ry * k * st];
                        s([r.center[0] + cs * l[0] - sn * l[1], r.center[1] + sn * l[0] + cs * l[1]])
                    }).collect();
                    painter.add(egui::Shape::closed_line(pts, egui::Stroke::new(1.0_f32, guide)));
                }
            }
            _ => {}
        }
        match r.kind {
            ruler::Kind::Radial => {
                let c = s(r.vp[0]);
                let faint = Color32::from_rgba_premultiplied(16, 60, 54, 60);
                for k in 0..36 {
                    let t = k as f32 / 36.0 * std::f32::consts::TAU;
                    painter.line_segment([c, c + Vec2::angled(t) * far], egui::Stroke::new(1.0_f32, faint));
                }
                painter.circle_filled(c, 4.0, ink);
                painter.circle_stroke(c, 8.0, egui::Stroke::new(1.5_f32, ink));
            }
            ruler::Kind::Straight | ruler::Kind::Parallel => {
                // линия на экране и нормаль в сторону полосы
                let (sn, cs) = r.angle.sin_cos();
                let a = s(r.pivot);
                let b = s([r.pivot[0] + cs * 100.0, r.pivot[1] + sn * 100.0]);
                let n0 = s([r.pivot[0] - sn * 100.0, r.pivot[1] + cs * 100.0]);
                let dir = (b - a).normalized();
                let nrm = (n0 - a).normalized();
                let far = painter.clip_rect().size().length();
                let quad = |d0: f32, d1: f32, col: Color32| {
                    let pts = vec![
                        a - dir * far + nrm * d0,
                        a + dir * far + nrm * d0,
                        a + dir * far + nrm * d1,
                        a - dir * far + nrm * d1,
                    ];
                    painter.add(egui::Shape::convex_polygon(pts, col, egui::Stroke::NONE));
                };
                quad(0.0, 8.0, edge);
                quad(8.0, ruler::BAND, band);
                cross(a);
                if r.lock_pivot {
                    painter.circle_stroke(a, 5.0, egui::Stroke::new(1.0_f32, ink));
                }
            }
            ruler::Kind::Perspective(_) => {
                let n = r.vps();
                let far = painter.clip_rect().size().length() * 2.0;
                let alpha = if r.ignore { 0.4 } else { 1.0 };
                let faint = Color32::from_rgba_premultiplied(16, 60, 54, 60).gamma_multiply(alpha);
                let through = Color32::from_rgba_premultiplied(30, 120, 105, 160).gamma_multiply(alpha);
                let dir = |at: [f32; 2], d: [f32; 2]| (s([at[0] + d[0] * 10.0, at[1] + d[1] * 10.0]) - s(at)).normalized();
                // горизонт
                let h = r.horizon();
                let c0 = s(r.vp[0]);
                let hd = dir(r.vp[0], h);
                painter.line_segment([c0 - hd * far, c0 + hd * far], egui::Stroke::new(1.0_f32, ink.gamma_multiply(alpha)));
                // веер лучей от каждой точки схода
                for v in &r.vp[..n] {
                    let c = s(*v);
                    for k in 0..24 {
                        let t = k as f32 / 24.0 * std::f32::consts::TAU;
                        painter.line_segment([c, c + Vec2::angled(t) * far], egui::Stroke::new(1.0_f32, faint));
                    }
                }
                // направляющие через курсор — куда пойдёт штрих
                if let Some(m) = painter.ctx().input(|i| i.pointer.hover_pos()).filter(|m| painter.clip_rect().contains(*m)) {
                    let mc = xf.to_canvas(m);
                    for g in r.guides([mc.x, mc.y]) {
                        let gd = dir([mc.x, mc.y], g);
                        painter.line_segment([m - gd * far, m + gd * far], egui::Stroke::new(1.0_f32, through));
                    }
                }
                // точки схода — зелёная, синяя, красная, как в меню SAI
                let cols = [Color32::from_rgb(40, 170, 60), Color32::from_rgb(50, 90, 220), Color32::from_rgb(210, 50, 50)];
                for (v, col) in r.vp[..n].iter().zip(cols) {
                    let c = s(*v);
                    painter.circle_filled(c, 4.0, col);
                    painter.circle_stroke(c, 8.0, egui::Stroke::new(1.5_f32, col));
                }
            }
            ruler::Kind::Ellipse | ruler::Kind::Concentric => {
                let z = self.zoom;
                let inset = ruler::RING / 2.0 / z;
                let n = 96;
                let pts: Vec<Pos2> = (0..n)
                    .map(|i| {
                        let t = i as f32 / n as f32 * std::f32::consts::TAU;
                        let (st, ct) = t.sin_cos();
                        let l = [(r.rx - inset).max(0.0) * ct, (r.ry - inset).max(0.0) * st];
                        let (sn, cs) = r.tilt.sin_cos();
                        s([r.center[0] + cs * l[0] - sn * l[1], r.center[1] + sn * l[0] + cs * l[1]])
                    })
                    .collect();
                painter.add(egui::Shape::closed_line(pts, egui::Stroke::new(ruler::RING, band)));
                let c = s(r.center);
                cross(c);
                if ctrl {
                    let (sn, cs) = r.tilt.sin_cos();
                    let corner = |x: f32, y: f32| s([r.center[0] + cs * x - sn * y, r.center[1] + sn * x + cs * y]);
                    let box_pts = [corner(-r.rx, -r.ry), corner(r.rx, -r.ry), corner(r.rx, r.ry), corner(-r.rx, r.ry)];
                    painter.add(egui::Shape::closed_line(box_pts.to_vec(), egui::Stroke::new(1.0_f32, ink)));
                    for p in box_pts {
                        painter.circle_filled(p, 3.5, ink);
                    }
                    painter.rect_filled(Rect::from_center_size(c, Vec2::splat(7.0)), 0.0, Color32::from_rgb(240, 150, 40));
                }
            }
        }
    }

    /// Свежее положение указателя для показа кружка кисти и пипетки. Для пера берём нативную
    /// позицию WM_POINTER (`GetPointerInfo`) или Touch/WinTab-пакет, а не системный курсор:
    /// системный курсор — это мышиная совместимость, он сглажен и отстаёт от кончика пера.
    /// Если пера в этом кадре нет, остаётся прежний выбор для мыши.
    fn fresh_cursor(&mut self, ctx: &egui::Context, rect: Rect, pointer: Option<Pos2>, touch: Option<Pos2>) -> Option<Pos2> {
        let focused = ctx.input(|i| i.focused);
        // Нативная позиция пера из WM_POINTER: не системный курсор и не мышиная совместимость.
        let native = if focused {
            self.last_touch_id
                .and_then(|id| crate::mouse_track::pointer_in_client(self.hwnd, self.ppp, id))
                .map(|(x, y)| Pos2::new(x, y))
                .filter(|p| rect.expand(2.0).contains(*p))
        } else {
            None
        };
        let touch = touch.filter(|p| rect.expand(2.0).contains(*p));
        // WinTab-пакеты дают x/y в физических пикселях экрана; переводим в точки окна.
        let wintab = self
            .pen
            .lock()
            .ok()
            .and_then(|s| s.pos_screen)
            .and_then(|(sx, sy)| {
                let (ox, oy) = crate::mouse_track::client_origin(self.hwnd)?;
                Some(Pos2::new((sx - ox as f32) / self.ppp, (sy - oy as f32) / self.ppp))
            })
            .filter(|p| rect.expand(2.0).contains(*p));
        let raw = if focused {
            crate::mouse_track::cursor_in_client(self.hwnd, self.ppp)
                .map(|(x, y)| Pos2::new(x, y))
                .filter(|p| rect.expand(2.0).contains(*p))
        } else {
            None
        };
        // Порядок при равном расстоянии: нативное перо, Touch, WinTab. Дальше от прошлого
        // показанного = свежее; так круг не отстаёт ни на кадр.
        let pen_candidates = [(native, 0u8), (touch, 1), (wintab, 2)];
        let have_pen = pen_candidates.iter().any(|(p, _)| p.is_some());
        let down = ctx.input(|i| i.pointer.primary_down());
        let mut out = if have_pen {
            match self.cursor_shown {
                None => pen_candidates.iter().find_map(|(p, _)| *p),
                Some(last) => {
                    let mut best: Option<(Pos2, f32, u8)> = None;
                    for (p, prio) in pen_candidates {
                        let Some(q) = p else { continue };
                        let d = (q - last).length();
                        let better = match best {
                            None => true,
                            Some((_, bd, bp)) => d > bd + 0.5 || ((d - bd).abs() <= 0.5 && prio < bp),
                        };
                        if better {
                            best = Some((q, d, prio));
                        }
                    }
                    best.map(|(q, _, _)| q)
                }
            }
        } else {
            // Мышь/неизвестный источник: прежний выбор между событием окна и системным
            // курсором, который успевает уйти вперёд при быстром движении.
            match (pointer, raw) {
                (Some(p), Some(r)) => {
                    let ahead = self.cursor_shown.map_or(true, |last| {
                        let (rd, pd) = ((r - last).length(), (p - last).length());
                        rd > pd + 1.0 && (down || (r - p).length() <= 320.0)
                    });
                    if ahead { Some(r) } else { Some(p) }
                }
                (None, Some(r)) => Some(r),
                (p, None) => p,
            }
        };
        // На наведении источник пера (нативный/WinTab) может обновляться реже кадров: если он не
        // сдвинулся с прошлого кадра, а системный курсор ушёл — берём курсор, иначе кружок стоит
        // рывками, хотя кадры идут ровно. При нажатом пере курсор отстаёт от кончика (мышиная
        // совместимость), поэтому там источник пера не трогаем.
        let pen_out = out;
        if have_pen && !down {
            let frozen = self.pen_base.is_some_and(|b| pen_out.is_some_and(|p| (p - b).length() <= 0.5));
            if frozen {
                if let (Some(p), Some(r)) = (pen_out, raw) {
                    if (r - p).length() > 0.5 && (r - p).length() <= 320.0 {
                        out = Some(r);
                    }
                }
            }
        }
        self.pen_cand = pen_out;
        self.cursor_shown = out;
        out
    }

    /// Кружок кисти или кончик пипетки. Рисуется в конце кадра, когда курсор уже
    /// перечитан после всей тяжёлой работы, поэтому не отстаёт от пера на кадр.
    fn paint_brush_cursor(&self, ctx: &egui::Context, painter: &egui::Painter, pos: Pos2, rect: Rect, picking: bool) {
        if picking {
            // Пипетка: кончик трубки — ровно в точке, из которой берётся цвет.
            draw_eyedropper(painter, pos, rect);
            ctx.set_cursor_icon(egui::CursorIcon::None);
            return;
        }
        if self.tool != Tool::Brush || self.tol_drag.is_some() {
            return;
        }
        let size = self.brushes[self.brush].params.size;
        let g = &self.brushes[self.brush].grain;
        let tip = g.tip.as_deref().and_then(paint_core::paper::stamp_of).or_else(|| (g.tip_ratio < 0.999).then(|| std::sync::Arc::new(paint_core::Stamp::new(1, 1, vec![255], None))));
        let mut drawn = false;
        if self.win.brush_circle {
            match tip {
                // отпечаток-картинка — её рамка с поворотом (большая сторона — размер кисти)
                Some(st) => {
                    let vx = ViewXf::new(rect, self.zoom, self.offset, self.view_angle, self.view_flip);
                    let c = vx.to_canvas(pos);
                    let k = size / st.width.max(st.height).max(1) as f32;
                    let (hw, hh) = (st.width as f32 * k / 2.0, st.height as f32 * k * g.tip_ratio / 2.0);
                    let (sin, cos) = g.tip_angle.to_radians().sin_cos();
                    // у картинки — её рамка, у сплюснутого круга — эллипс
                    let outline: Vec<(f32, f32)> = if g.tip.is_some() {
                        vec![(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh), (-hw, -hh)]
                    } else {
                        (0..=48).map(|i| (i as f32 / 48.0 * std::f32::consts::TAU).sin_cos()).map(|(sn, cs)| (cs * hw, sn * hh)).collect()
                    };
                    let pts: Vec<Pos2> = outline.iter().map(|&(x, y)| vx.to_screen(c + Vec2::new(x * cos - y * sin, x * sin + y * cos))).collect();
                    painter.add(egui::Shape::line(pts, egui::Stroke::new(1.0_f32, Color32::from_gray(90))));
                }
                None => {
                    painter.circle_stroke(pos, (size * self.zoom / 2.0).max(1.0), egui::Stroke::new(1.0_f32, Color32::from_gray(90)));
                    // при «минимальном нажиме» — ещё и кружок наименьшего размера (SAI 2024+)
                    let bp = &self.brushes[self.brush].params;
                    if self.opts.min_pressure > 0.0 && bp.size_by_pressure && bp.min_size < 0.999 {
                        let r = (bp.diameter_at(0.0) * self.zoom / 2.0).max(1.0);
                        painter.circle_stroke(pos, r, egui::Stroke::new(1.0_f32, Color32::from_gray(150)));
                    }
                }
            }
            drawn = true;
        }
        if self.win.dot_cursor {
            painter.circle_filled(pos, 1.5, Color32::from_gray(40));
            ctx.set_cursor_icon(egui::CursorIcon::None);
            drawn = true;
        }
        // На холсте не оставляем системную стрелку рядом с кружком: иначе на быстром движении
        // видно расстояние между ними, и кажется, что круг отстаёт. Курсор здесь — сам кружок
        // (как в SAI); точку в его середине даёт «Курсор-точка у кистей».
        if drawn {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
    }

    /// Кружок кисти/пипетка в самом конце кадра: указатель перечитывается после пересчёта
    /// плиток и всей тяжёлой работы, а фигура добавляется поверх интерфейса — в тот же кадр,
    /// который сейчас уйдёт на экран. Так круг стоит там, где перо в этот момент, а не там,
    /// где оно было в начале кадра.
    fn paint_cursor_end(&mut self, ctx: &egui::Context) {
        let Some(c) = self.cursor_end.take() else {
            self.hover_last = None;
            return;
        };
        if !ctx.input(|i| i.focused) {
            self.hover_last = None;
            return;
        }
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let Some(pos) = self.fresh_cursor(ctx, c.rect, pointer, c.touch).filter(|p| c.rect.contains(*p)) else {
            self.hover_last = None;
            return;
        };
        // Над холстом открыто окно или меню (палитра, диалог) — там кружок не рисуем.
        if ctx.layer_id_at(pos).is_some_and(|l| l.order != egui::Order::Background) {
            self.hover_last = None;
            return;
        }
        let painter = ctx
            .layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("brush_cursor_end")))
            .with_clip_rect(c.rect);
        let visible = c.picking || (self.tool == Tool::Brush && self.tol_drag.is_none() && (self.win.brush_circle || self.win.dot_cursor));
        self.paint_brush_cursor(ctx, &painter, pos, c.rect, c.picking);
        if !visible {
            self.hover_last = None;
            return;
        }
        // Замер кадров наведения (`PAINT_HOVER`): сколько на самом деле идёт кадр, когда
        // перо только висит над холстом (60 Гц — 16,7 мс; 30 Гц — 33,3 мс).
        if self.hover_log {
            let now = Instant::now();
            if let Some(last) = self.hover_last {
                self.hover_ms.push(now.duration_since(last).as_secs_f32() * 1000.0);
            }
            self.hover_last = Some(now);
            if self.hover_ms.len() >= 80 {
                let mut v = std::mem::take(&mut self.hover_ms);
                v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let n = v.len();
                eprintln!("hover: n={n} median={:.2} p90={:.2} min={:.2} max={:.2} ms", v[n / 2], v[(n * 9 / 10).min(n - 1)], v[0], v[n - 1]);
            }
        }
        // Окно само просит кадры только по событиям мыши, а у пера они приходят реже экрана:
        // кружок дёргается. Пока он смещается, просим следующий кадр сами; когда перо стоит —
        // не просим, окно снова спит. Во время штриха этого не делаем, там свой бюджет.
        let moved = self.hover_pos.map_or(true, |p| (pos - p).length() > 0.25);
        self.hover_pos = Some(pos);
        if self.hover_pump && moved && self.live.is_none() {
            ctx.request_repaint();
        }
    }

    /// Размер кисти или «Пластики» правили из панели: указатель в этот момент стоит на
    /// полосе размера, а не на холсте, и обычный кружок кисти не виден. Показываем кружок
    /// настоящего размера в центре области холста, чтобы размер был виден сразу.
    pub(crate) fn size_preview_touch(&mut self, ctx: &egui::Context) {
        self.size_preview = Some(Instant::now());
        ctx.request_repaint();
    }

    /// Кружок размера в центре холста (пока правят размер; гаснет через 0,6 с после правки).
    fn paint_size_preview(&mut self, ctx: &egui::Context, painter: &egui::Painter, rect: Rect) {
        let Some(at) = self.size_preview else { return };
        let hold = Duration::from_millis(600);
        let left = hold.saturating_sub(at.elapsed());
        if left.is_zero() {
            self.size_preview = None;
            return;
        }
        let size = self.brushes[self.brush].params.size;
        // «Пластика» смещает пиксели в радиусе `(size * 0.5).max(4.0)` — кружок повторяет
        // её настоящую область, у кистей радиус — половина размера.
        let radius = if self.tool == Tool::Brush && self.kind() == ToolKind::Liquify {
            (size * 0.5).max(4.0)
        } else {
            (size * 0.5).max(1.0)
        };
        painter.circle_stroke(rect.center(), (radius * self.zoom).max(1.0), egui::Stroke::new(1.0_f32, Color32::from_gray(90)));
        ctx.request_repaint_after(left);
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        // Поле холста закрашиваем на всю вкладку: иначе просветы у края остаются чёрными.
        ui.painter().rect_filled(ui.max_rect(), 0.0, sai_ui::field());
        let (rect, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        self.view = rect;
        // кнопки пера (средняя и правая кнопки мыши): пипетка, палитра, отмена — по настройкам
        let (mid_click, right_click) = (response.middle_clicked(), response.secondary_clicked());
        let click_pos = response.interact_pointer_pos();
        for (clicked, action) in [(mid_click, self.opts.btn_middle), (right_click, self.opts.btn_right)] {
            if !clicked {
                continue;
            }
            match action {
                2 => {
                    if let Some(p) = click_pos {
                        let c = ViewXf::new(rect, self.zoom, self.offset, self.view_angle, self.view_flip).to_canvas(p);
                        self.pick_color(c.x, c.y);
                    }
                }
                3 => {
                    self.popup_at = click_pos;
                    self.popup_frame = ui.ctx().cumulative_pass_nr();
                    ui.ctx().request_repaint();
                }
                4 => self.undo(),
                _ => {}
            }
        }
        if self.opts.popup_palette && self.opts.btn_right == 0 && right_click {
            self.popup_at = response.interact_pointer_pos();
            self.popup_frame = ui.ctx().cumulative_pass_nr();
            ui.ctx().request_repaint();
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, sai_ui::field());
        let (w, h) = (self.doc.width as f32, self.doc.height as f32);
        if self.fit_pending && rect.width() > 10.0 {
            if let Some(fz) = self.fit_zoom() {
                self.zoom = fz;
            }
            self.offset = Vec2::new(
                (w - rect.width() / self.zoom) / 2.0,
                (h - rect.height() / self.zoom) / 2.0,
            );
            self.fit_pending = false;
        }

        // Масштаб колесом — вокруг указателя; перетаскивание средней кнопкой или «Рукой» — сдвиг.
        // Строки колеса egui переводит в точки с этим множителем (40 по умолчанию).
        let line_scroll = ui.ctx().options(|o| o.line_scroll_speed);
        let (mut scroll, mut zoom_delta, mut wheel_pan, mut rotate, mut middle, space, pointer, mut moves, mut pressed, mut released, touches, touch_moves, touch_id) = ui
            .input(|i| {
                let moves: Vec<Pos2> = i
                    .events
                    .iter()
                    .filter_map(|e| {
                        if let egui::Event::PointerMoved(p) = e {
                            Some(*p)
                        } else {
                            None
                        }
                    })
                    .collect();
                let touches: Vec<(egui::TouchPhase, Option<f32>)> = i
                    .events
                    .iter()
                    .filter_map(|e| {
                        if let egui::Event::Touch { phase, force, .. } = e {
                            Some((*phase, *force))
                        } else {
                            None
                        }
                    })
                    .collect();
                // Позиции касаний/пера отдельно от PointerMoved: на Windows Ink перо может
                // приходить только Touch, и без них у «Листка» был бы один прыжок за кадр.
                let touch_moves: Vec<Pos2> = i
                    .events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::Touch { phase: egui::TouchPhase::Start | egui::TouchPhase::Move, pos, .. } => Some(*pos),
                        _ => None,
                    })
                    .collect();
                let touch_id: Option<u64> = i.events.iter().rev().find_map(|e| match e {
                    egui::Event::Touch { phase: egui::TouchPhase::Start | egui::TouchPhase::Move, id, .. } => Some(id.0),
                    _ => None,
                });
                (
                    i.smooth_scroll_delta.y,
                    i.zoom_delta(),
                    {
                        // Двухпальцевый тачпад приходит точками, колесо — строками. Мелкие
                        // дробные точки — это тачпад; они двигают холст, а не масштаб.
                        let mut pan = Vec2::ZERO;
                        for event in &i.events {
                            if let egui::Event::MouseWheel { unit, delta, modifiers } = event {
                                // Точки — «гладкий» тачпад Unix/macOS; на Windows тачпад
                                // приходит строками, но дробными (колесо — ровно 1.0).
                                let (trackpad, points) = match unit {
                                    egui::MouseWheelUnit::Point => {
                                        (delta.length() < 8.0 || delta.x.fract() != 0.0 || delta.y.fract() != 0.0, *delta)
                                    }
                                    egui::MouseWheelUnit::Line => {
                                        (delta.length() < 1.0 || delta.x.fract() != 0.0 || delta.y.fract() != 0.0, *delta * line_scroll)
                                    }
                                    egui::MouseWheelUnit::Page => (false, *delta),
                                };
                                if trackpad && !modifiers.ctrl && !modifiers.command && !modifiers.mac_cmd {
                                    pan += if modifiers.shift { Vec2::new(points.x + points.y, 0.0) } else { points };
                                }
                            }
                        }
                        pan
                    },
                    mac_gesture::take_rotation_radians(),
                    (i.pointer.middle_down() && self.opts.btn_middle == 1) || (i.pointer.secondary_down() && self.opts.btn_right == 1),
                    i.key_down(egui::Key::Space),
                    i.pointer.latest_pos(),
                    moves,
                    i.pointer.primary_pressed(),
                    i.pointer.primary_released(),
                    touches,
                    touch_moves,
                    touch_id,
                )
            });
        // Перо через Windows Ink приходит касанием с силой нажима.
        if let Some(id) = touch_id {
            self.last_touch_id = Some(id);
        } else if touch_moves.is_empty() && !moves.is_empty() {
            // Движение мыши без касания — прошлый id пера уже не актуален.
            self.last_touch_id = None;
        }
        // Кружок кисти и пипетка показываются по самому свежему положению: системный курсор
        // обгоняет события окна, когда перо быстро ведут сразу после касания.
        let cursor = self.fresh_cursor(ui.ctx(), rect, pointer, touch_moves.last().copied());
        // Несколько видов ввода: принимает тот, в котором нажали; другой только показывает.
        if pressed && response.hovered() {
            self.input_view = self.drawing_view;
        }
        if self.input_view != self.drawing_view {
            pressed = false;
            released = false;
            moves.clear();
            middle = false;
            if !response.hovered() {
                scroll = 0.0;
                zoom_delta = 1.0;
                wheel_pan = Vec2::ZERO;
            }
        }
        // указатель над окном поверх холста (опорная картинка, «История», диалоги): колесо и
        // нажатие — этому окну, не холсту; начатый мазок отпускается как обычно
        let covered = pointer.is_some_and(|p| ui.ctx().layer_id_at(p).is_some_and(|l| l.order != egui::Order::Background));
        if covered {
            scroll = 0.0;
            zoom_delta = 1.0;
            wheel_pan = Vec2::ZERO;
            pressed = false;
        }
        // Пипетка фильтра «Заменить цвет»: первый щелчок по холсту берёт цвет, а не рисует.
        if pressed && response.hovered() && !covered {
            if let Some(pos) = cursor.filter(|p| rect.contains(*p)) {
                let c = ViewXf::new(rect, self.zoom, self.offset, self.view_angle, self.view_flip).to_canvas(pos);
                if self.filter_pick_source_at(c.x, c.y) {
                    pressed = false;
                    released = false;
                    moves.clear();
                }
            }
        }
        for (phase, force) in touches {
            match phase {
                egui::TouchPhase::Start | egui::TouchPhase::Move => {
                    self.touch_down = true;
                    match force {
                        Some(f) => self.touch_force = Some(f.clamp(0.0, 1.0)),
                        // Перо уже известно, а силы нет — это касание легче первого уровня нажима.
                        None if self.touch_force.is_some() => self.touch_force = Some(0.0),
                        None => {}
                    }
                }
                egui::TouchPhase::End | egui::TouchPhase::Cancel => self.touch_down = false,
            }
        }
        // Esc — как в C3: короткий тап возвращает угол, двойной переключает вписанный
        // масштаб и 100 %, удержание с нажатой мышью даёт только масштаб/поворот.
        // Клавиатурный автоповтор не считается новым нажатием; long press без мыши ничего не делает.
        let (esc_press, esc_release, esc_down, now) = ui.input(|i| {
            let press = i.raw.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. }));
            let release = i.raw.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Escape, pressed: false, .. }));
            (press, release, i.key_down(egui::Key::Escape), i.time)
        });
        let esc_idle = self.live.is_none()
            && self.transform.is_none()
            && self.gradient.is_none()
            && self.line_plot.is_none()
            && self.sel_poly.is_none()
            && self.sel_drag.is_none()
            && self.text_edit.is_none()
            && self.opts_edit.is_none()
            && !ui.ctx().wants_keyboard_input();
        let esc_enabled = self.opts.esc_nav && esc_idle;
        if esc_press {
            // Если кнопка/перо уже были нажаты до Esc, это не начало Esc-навигации:
            // иначе долгое удержание Esc с лежащим пером даёт случайный зум/поворот.
            let pointer_down_at_press = ui.input(|i| i.pointer.any_down());
            self.esc_state = EscState {
                down_at: Some(now),
                used: false,
                blocked: pointer_down_at_press,
                nav: None,
            };
        }
        if esc_enabled && esc_down {
            if pressed && response.hovered() && !covered && !self.esc_state.blocked && self.esc_state.nav.is_none() {
                if let Some(p) = pointer {
                    let xf = ViewXf::new(rect, self.zoom, self.offset, self.view_angle, self.view_flip);
                    self.esc_state.nav = Some(EscNav { anchor: p, doc: xf.to_canvas(p), last: p, axis: None });
                    self.esc_state.used = true;
                }
            }
            if let (Some(nav), Some(p)) = (self.esc_state.nav.as_mut(), pointer) {
                let mouse_down = ui.input(|i| i.pointer.primary_down());
                if mouse_down {
                    let moved = p - nav.last;
                    let threshold = if nav.axis.is_none() { ESC_NAV_START_PX } else { 2.0 };
                    if moved.x.is_finite() && moved.y.is_finite() && moved.length() >= threshold {
                        let vertical = match nav.axis {
                            Some(prev) => {
                                let (kept, other) = if prev { (moved.y.abs(), moved.x.abs()) } else { (moved.x.abs(), moved.y.abs()) };
                                if other > kept * 1.4 { !prev } else { prev }
                            }
                            None => moved.y.abs() >= moved.x.abs(),
                        };
                        let prev_pos = nav.last;
                        nav.last = p;
                        nav.axis = Some(vertical);
                        if vertical {
                            // Масштаб — вокруг точки нажатия: она остаётся под пером.
                            self.zoom = (self.zoom * (-moved.y / 100.0).exp2()).clamp(0.02, 32.0);
                            let after = ViewXf::new(rect, self.zoom, self.offset, self.view_angle, self.view_flip);
                            self.offset += nav.doc - after.to_canvas(nav.anchor);
                        } else {
                            // Поворот — строго вокруг центра области просмотра, как у
                            // Rotate View: тянем по окружности, сверху и снизу направления
                            // противоположные; в самом центре радиус ~0 и поворота нет.
                            let pivot = rect.center();
                            let from = prev_pos - pivot;
                            let to = p - pivot;
                            if from.length() > 4.0 && to.length() > 4.0 {
                                let mut da = to.angle() - from.angle();
                                if da > std::f32::consts::PI {
                                    da -= std::f32::consts::TAU;
                                } else if da < -std::f32::consts::PI {
                                    da += std::f32::consts::TAU;
                                }
                                if self.view_flip {
                                    da = -da;
                                }
                                let mut deg = self.view_angle.to_degrees() + da.to_degrees();
                                if ui.input(|i| i.modifiers.shift) {
                                    deg = (deg / 15.0).round() * 15.0;
                                }
                                // Меняем только угол: offset не трогаем, поэтому точка
                                // документа под центром экрана остаётся на месте.
                                self.view_angle = wrap_angle(deg).to_radians();
                            }
                        }
                    }
                }
                if !mouse_down {
                    self.esc_state.nav = None;
                }
            }
            pressed = false;
            released = false;
            moves.clear();
        } else if !esc_down {
            self.esc_state.nav = None;
        }
        if esc_release {
            let first_down = self.esc_state.down_at;
            let held = first_down.map_or(0.0, |t| now - t);
            let used = self.esc_state.used;
            let blocked = self.esc_state.blocked;
            self.esc_state.down_at = None;
            self.esc_state.nav = None;
            if esc_enabled && !used && !blocked && held <= ESC_TAP_SECONDS {
                // Короткий Esc сразу возвращает угол; двойного переключения больше нет.
                self.set_view_angle_about_center(rect, 0.0);
            }
        }
        if !esc_down && !esc_press && !esc_release {
            self.esc_state.down_at = None;
            self.esc_state.nav = None;
        }
        // Esc мог изменить угол/масштаб выше; все дальнейшие экранные преобразования
        // должны видеть уже новое состояние, а не кадр до сброса.
        // Жест поворота двумя пальцами (macOS): winit не отдаёт его в egui, угол берём из NSEvent.
        if rotate.is_finite() && rotate.abs() > 1e-6 {
            if pointer.is_some_and(|p| rect.contains(p)) {
                let angle = wrap_angle(self.view_angle.to_degrees() + rotate.to_degrees()).to_radians();
                self.set_view_angle_about_center(rect, angle);
            }
        }
        let (vang, vflip) = (self.view_angle, self.view_flip);
        let to_canvas = |p: Pos2, zoom: f32, offset: Vec2| -> Vec2 { ViewXf::new(rect, zoom, offset, vang, vflip).to_canvas(p) };
        let wheel_here = response.hovered() && wheel_pan != Vec2::ZERO;
        if wheel_here {
            // Хвост сглаженного колеса не должен превратиться в масштаб после панорамы.
            self.wheel_pan_until = now + 0.18;
        }
        if let Some(pos) = pointer.filter(|p| rect.contains(*p)) {
            let factor = if zoom_delta != 1.0 {
                zoom_delta
            } else if wheel_pan == Vec2::ZERO && now >= self.wheel_pan_until && scroll != 0.0 {
                // «Настройки → колесо наоборот»
                (if self.opts.swap_zoom { -scroll } else { scroll } / 240.0).exp()
            } else {
                1.0
            };
            if factor != 1.0 {
                let anchor = to_canvas(pos, self.zoom, self.offset);
                self.zoom = (self.zoom * factor).clamp(0.02, 32.0);
                self.offset += anchor - to_canvas(pos, self.zoom, self.offset);
            }
        }
        let esc_nav_active = esc_enabled && esc_down;
        // Обычная «рука»/пробел/средняя кнопка не должны двигать холст, пока зажат Esc:
        // иначе долгое удержание Esc с случайно зажатой кнопкой/пером даёт рывок панорамы.
        let pan_mode = !esc_nav_active && (middle || space || self.tool == Tool::Hand);
        let panning = pan_mode || esc_nav_active;
        // Панорама с инерцией: скорость руки/тачпада за последние кадры, после отпускания
        // холст скользит и плавно останавливается. Свежий щелчок или клавиша гасят скольжение.
        let hand_drag = pan_mode && (response.dragged() || middle);
        let hand_delta = if hand_drag { ui.input(|i| i.pointer.delta()) } else { Vec2::ZERO };
        let pan_dt = self.pan_flick.tick(now);
        let pan_interrupt = esc_press
            || ui.input(|i| {
                i.pointer.any_pressed()
                    || i.raw
                        .events
                        .iter()
                        .any(|e| matches!(e, egui::Event::Key { pressed: true, repeat: false, .. }))
            });
        if pan_interrupt {
            self.pan_flick.stop();
        }
        if hand_drag || wheel_here {
            self.pan_flick.track(now, pan_dt, hand_delta + if wheel_here { wheel_pan } else { Vec2::ZERO });
        } else {
            if self.pan_flick.dragging {
                self.pan_flick.release(now);
            }
            if let Some(delta) = self.pan_flick.step(pan_dt) {
                self.offset -= ViewXf::new(rect, self.zoom, self.offset, vang, vflip).vec_to_canvas(delta);
            }
        }
        if wheel_here {
            self.offset -= ViewXf::new(rect, self.zoom, self.offset, vang, vflip).vec_to_canvas(wheel_pan);
        }
        if self.pan_flick.gliding() {
            ui.ctx().request_repaint();
        }
        if wheel_here || hand_drag || self.pan_flick.gliding() {
            self.view_busy_until = Some(Instant::now() + Duration::from_millis(160));
        }
        let ctrl = ui.input(|i| i.modifiers.command);
        let alt = ui.input(|i| i.modifiers.alt);
        if self.puppet_takes_mouse(pressed && response.hovered() && !panning) {
            // марионетка: булавки
            let xf = ViewXf::new(rect, self.zoom, self.offset, vang, vflip);
            let up = released || !ui.input(|i| i.pointer.primary_down());
            self.puppet_mouse(pointer.map(|p| xf.to_canvas(p)), pressed, up, ctrl);
        } else if self.s3d_takes_mouse(pressed && response.hovered() && !panning) {
            // слой 3D: мышь вращает камеру или сустав
            let xf = ViewXf::new(rect, self.zoom, self.offset, vang, vflip);
            let pts: Vec<Vec2> = moves.iter().map(|p| xf.to_canvas(*p)).collect();
            let mods = ui.input(|i| i.modifiers);
            let up = released || !ui.input(|i| i.pointer.primary_down());
            self.s3d_mouse(pointer.map(|p| xf.to_canvas(p)), &pts, pressed, up, mods);
        } else if self.transform.is_some() && !panning {
            let zoom = self.zoom;
            let vx = ViewXf::new(rect, zoom, self.offset, vang, vflip);
            let screen = |c: Vec2| vx.to_screen(c);
            if pressed && response.hovered() {
                if let (Some(pos), Some(t)) = (pointer, self.transform.as_mut()) {
                    let c = to_canvas(pos, zoom, self.offset);
                    let near = t.handle_points().into_iter().find(|&(_, p)| (screen(p) - pos).length() < 8.0).map(|h| h.0);
                    // Ctrl + угол (в режиме «Деформация» — без Ctrl) — свободная деформация: дальше
                    // каждый угол двигается отдельно
                    let kind = self.transform_kind;
                    let near = match near {
                        Some(Handle::Scale(..)) if kind == TransformKind::Rotate => Some(Handle::Rotate),
                        Some(Handle::Scale(hx, hy)) if (ctrl || kind == TransformKind::Deform) && hx != 0 && hy != 0 => {
                            t.quad = Some(t.corners());
                            Some(Handle::Corner(match (hx, hy) {
                                (-1, -1) => 0,
                                (1, -1) => 1,
                                (1, 1) => 2,
                                _ => 3,
                            }))
                        }
                        other => other,
                    };
                    let inside = t.contains(c);
                    let free = t.quad.is_some();
                    let handle = near.unwrap_or(if inside || free { Handle::Move } else { Handle::Rotate });
                    // «Размер» не поворачивает
                    if !(kind == TransformKind::Resize && handle == Handle::Rotate) {
                        t.drag = Some((handle, c));
                    }
                }
            } else if let Some(t) = self.transform.as_mut() {
                if let Some((h, mut last)) = t.drag {
                    for pos in &moves {
                        let c = to_canvas(*pos, zoom, self.offset);
                        t.drag_to(h, last, c);
                        last = c;
                    }
                    t.drag = Some((h, last));
                }
            }
            if released {
                if let Some(t) = self.transform.as_mut() {
                    t.drag = None;
                    t.dirty = true;
                }
                self.update_transform(false);
            } else if self.transform.as_ref().is_some_and(|t| t.dirty) {
                self.update_transform(true);
            }
        } else if self.ruler_drag.is_some()
            || (!panning && self.live.is_none() && pressed && response.hovered() && ctrl && self.ruler_grip(pointer, rect).is_some())
        {
            // Правка линейки Ctrl + перетаскиванием (как в SAI): над полосой или рамкой.
            let xf = ViewXf::new(rect, self.zoom, self.offset, vang, vflip);
            let c = |p: Pos2| { let v = xf.to_canvas(p); [v.x, v.y] };
            if self.ruler_drag.is_none() {
                if let (Some(pos), Some(g)) = (pointer, self.ruler_grip(pointer, rect)) {
                    self.ruler_drag = Some((g, c(pos)));
                }
            } else if let Some((g, mut last)) = self.ruler_drag {
                for pos in &moves {
                    let now = c(*pos);
                    self.ruler.drag(g, last, now);
                    last = now;
                }
                self.ruler_drag = Some((g, last));
            }
            if released || !ui.input(|i| i.pointer.primary_down()) {
                self.ruler_drag = None;
            }
        } else if self.move_drag.is_some() || (!panning && self.live.is_none() && pressed && response.hovered() && (self.tool == Tool::Move || (ctrl && !self.move_guarded()))) {
            // Перемещение: инструмент «Перемещение» или Ctrl + перетаскивание (как в SAI).
            if self.move_drag.is_none() {
                if let Some(pos) = pointer {
                    self.begin_move(to_canvas(pos, self.zoom, self.offset));
                }
            } else {
                for pos in &moves {
                    self.update_move(to_canvas(*pos, self.zoom, self.offset));
                }
            }
            if released {
                self.end_move();
            }
        } else if pan_mode && (response.dragged() || middle) {
            let delta = ui.input(|i| i.pointer.delta());
            self.offset -= ViewXf::new(rect, self.zoom, self.offset, vang, vflip).vec_to_canvas(delta);
        } else if self.tool == Tool::RotateView {
            if response.double_clicked() {
                self.rotate_view(0.0);
            } else if response.dragged() {
                if let Some(pos) = pointer {
                    let c = rect.center();
                    if let Some(prev) = self.rot_last {
                        let (from, to) = (prev - c, pos - c);
                        if from.length() > 4.0 && to.length() > 4.0 {
                            let mut da = to.angle() - from.angle();
                            if da > std::f32::consts::PI {
                                da -= std::f32::consts::TAU;
                            } else if da < -std::f32::consts::PI {
                                da += std::f32::consts::TAU;
                            }
                            // в зеркальном виде поворот идёт в обратную сторону
                            let da = if self.view_flip { -da } else { da };
                            // не через rotate_view: шаг 0 там значит «сбросить»
                            if da != 0.0 {
                                self.rotate_view(da.to_degrees());
                            }
                        }
                    }
                    self.rot_last = Some(pos);
                }
            } else {
                self.rot_last = None;
            }
        } else if self.tool == Tool::Zoom {
            if response.clicked() {
                if let Some(pos) = response.interact_pointer_pos() {
                    let anchor = to_canvas(pos, self.zoom, self.offset);
                    let out = ui.input(|i| i.modifiers.alt);
                    self.zoom = (if out {
                        self.zoom / 1.5
                    } else {
                        self.zoom * 1.5
                    })
                    .clamp(0.02, 32.0);
                    self.offset += anchor - to_canvas(pos, self.zoom, self.offset);
                }
            }
        } else if self.tol_drag.is_some() || (pressed && response.hovered() && self.tol_tool().is_some_and(|wand| wand || !ui.input(|i| i.modifiers.alt))) {
            // Допуск палочки и заливки — протяжкой по холсту: влево меньше, вправо больше.
            let still = self.tol_tool();
            if self.tol_drag.as_ref().is_some_and(|d| still != Some(d.wand)) {
                // инструмент сменили на ходу — показ отменяем без правки
                self.cancel_tol_drag();
            }
            if self.tol_drag.is_none() {
                if let (Some(wand), Some(pos)) = (self.tol_tool(), pointer) {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    let mods = ui.input(|i| i.modifiers);
                    let mode = if wand && (mods.shift || mods.alt) { Combine::from_modifiers(mods.shift, mods.alt) } else { self.sel_mode };
                    self.begin_tol_drag(wand, pos.x, c, mode);
                }
            } else {
                if let Some(pos) = pointer {
                    self.update_tol_drag(pos.x);
                    if let Some(wait) = self.tol_drag_tick(now) {
                        ui.ctx().request_repaint_after(Duration::from_secs_f64(wait));
                    }
                }
                if response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
            }
            if released || !ui.input(|i| i.pointer.primary_down()) {
                self.end_tol_drag(now);
            }
        } else if self.tool == Tool::Fill {
            if pressed && response.hovered() {
                if let Some(pos) = pointer {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    self.fill_at(c.x, c.y);
                }
            }
        } else if self.tool == Tool::Brush && self.kind() == ToolKind::Bucket && !ui.input(|i| i.modifiers.alt) {
            // «Заливка» из сетки (Bucket в SAI) — как ведро
            if pressed && response.hovered() {
                if let Some(pos) = pointer {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    self.fill_at(c.x, c.y);
                }
            }
        } else if self.tool == Tool::Brush && self.kind() == ToolKind::Gradient && !ui.input(|i| i.modifiers.alt) {
            if pressed && response.hovered() {
                if let Some(pos) = pointer {
                    self.gradient_press(to_canvas(pos, self.zoom, self.offset));
                }
            } else if let (Some(e), Some(pos)) = (self.gradient.as_mut(), moves.last()) {
                if let Some(h) = e.drag {
                    let c = to_canvas(*pos, self.zoom, self.offset);
                    let p = [c.x as f64, c.y as f64];
                    if h == 0 {
                        e.g.from = p;
                    } else {
                        e.g.to = p;
                    }
                    e.dirty = true;
                }
            }
            if released {
                if let Some(e) = self.gradient.as_mut() {
                    e.drag = None;
                }
            }
        } else if self.tool == Tool::Text {
            if pressed && response.hovered() {
                if let Some(pos) = pointer {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    self.begin_text(c.x as f64, c.y as f64);
                }
            }
        } else if self.tool == Tool::Brush && self.kind() == ToolKind::Liquify
            && !(alt && self.live.is_none())
        {
            if pressed && response.hovered() && !alt {
                if let Some(pos) = pointer {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    self.liquify_press(c);
                }
            }
            if !alt {
                if self.liquify_last.is_some() {
                    for pos in &moves {
                        let c = to_canvas(*pos, self.zoom, self.offset);
                        self.liquify_move(c);
                    }
                }
            }
            if released {
                self.liquify_end();
            }
        } else if self.tool == Tool::Brush && self.kind() == ToolKind::Willow {
            if pressed && response.hovered() {
                if let Some(pos) = pointer {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    self.willow_press(c);
                }
            }
            if self.willow_last.is_some() {
                let before = self.willow_points.len();
                // Сырой путь курсора (1 мс) важнее кадровых событий и для мыши, и для пера:
                // Windows Ink присылает перо одним Touch на кадр, поэтому без него быстрый
                // штрих снова становится ломаной. Если сырых точек нет — берём события кадра.
                let mut tracked = self.willow_track_points(ui.ctx(), pointer.or_else(|| touch_moves.last().copied()));
                tracked.retain(|p| rect.contains(*p));
                if !tracked.is_empty() {
                    for pos in tracked {
                        let c = to_canvas(pos, self.zoom, self.offset);
                        self.willow_move(c);
                    }
                } else {
                    for pos in &moves {
                        let c = to_canvas(*pos, self.zoom, self.offset);
                        self.willow_move(c);
                    }
                    for pos in &touch_moves {
                        let c = to_canvas(*pos, self.zoom, self.offset);
                        self.willow_move(c);
                    }
                    if let Some(pos) = pointer.filter(|p| rect.contains(*p)) {
                        let c = to_canvas(pos, self.zoom, self.offset);
                        self.willow_move(c);
                    }
                }
                // Один пересчёт маски на кадр, а не на каждую точку пути.
                if self.willow_points.len() > before {
                    self.willow_refresh();
                }
            }
            if released {
                if let Some(pos) = pointer.filter(|p| rect.contains(*p)) {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    self.willow_finish_point(c);
                }
                self.willow_end();
            }
        } else if self.tool == Tool::Brush && self.kind() == ToolKind::LassoFill && !ui.input(|i| i.modifiers.alt) {
            let xf = ViewXf::new(rect, self.zoom, self.offset, vang, vflip);
            let pts: Vec<Vec2> = moves.iter().map(|p| xf.to_canvas(*p)).collect();
            let at = pointer.filter(|_| response.hovered()).map(|p| xf.to_canvas(p));
            let down = ui.input(|i| i.pointer.primary_down());
            self.lasso_fill_input(at, &pts, pressed && response.hovered(), released, response.double_clicked(), down);
        } else if self.tool == Tool::Brush && self.kind() == ToolKind::EncloseFill && !ui.input(|i| i.modifiers.alt) {
            let xf = ViewXf::new(rect, self.zoom, self.offset, vang, vflip);
            let pts: Vec<Vec2> = moves.iter().map(|p| xf.to_canvas(*p)).collect();
            let at = pointer.filter(|_| response.hovered()).map(|p| xf.to_canvas(p));
            let down = ui.input(|i| i.pointer.primary_down());
            let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape) || i.pointer.secondary_down());
            self.enclose_fill_input(at, &pts, pressed && response.hovered(), released, cancel, down);
        } else if matches!(self.tool, Tool::Marquee | Tool::Lasso | Tool::Wand) {
            // Выделение: Shift — добавить, Alt — вычесть, Shift+Alt — пересечь.
            let poly = self.tool == Tool::Lasso && self.lasso_polygon;
            // двойной щелчок закрывает многоугольник; его нажатие новую вершину не ставит
            let closed = poly && response.double_clicked();
            if closed {
                self.close_polygon();
            }
            let mods = ui.input(|i| i.modifiers);
            // Shift/Alt — как в SAI, без них — режим кнопок панели
            let mode = if mods.shift || mods.alt { Combine::from_modifiers(mods.shift, mods.alt) } else { self.sel_mode };
            if pressed && !closed && response.hovered() {
                if let Some(pos) = pointer {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    if self.tool == Tool::Wand {
                        self.wand_at(c.x, c.y, mode);
                    } else if poly {
                        match self.sel_poly.as_mut() {
                            Some(d) => {
                                if d.points.last() != Some(&c) {
                                    d.points.push(c);
                                }
                            }
                            None => self.sel_poly = Some(SelDrag { points: vec![c], mode, fill: false }),
                        }
                    } else {
                        // лассо сглаживается, как штрих (SAI 2026-10)
                        self.smoother = Stabilizer::with_level(self.stabilizer);
                        let first = if self.tool == Tool::Lasso { let q = self.smoother.push(InputPoint { x: c.x, y: c.y, pressure: 1.0 }); Vec2::new(q.x, q.y) } else { c };
                        self.sel_drag = Some(SelDrag { points: vec![first, first], mode, fill: false });
                    }
                }
            } else if let Some(d) = self.sel_drag.as_mut() {
                for pos in &moves {
                    let c = to_canvas(*pos, self.zoom, self.offset);
                    if self.tool == Tool::Lasso {
                        let q = self.smoother.push(InputPoint { x: c.x, y: c.y, pressure: 1.0 });
                        d.points.push(Vec2::new(q.x, q.y));
                    } else {
                        d.points[1] = c;
                    }
                }
            }
            if released {
                if let Some(mut d) = self.sel_drag.take() {
                    if self.tool == Tool::Lasso {
                        d.points.extend(self.smoother.finish().into_iter().map(|q| Vec2::new(q.x, q.y)));
                    }
                    let area = if self.tool == Tool::Lasso {
                        let pts: Vec<[f64; 2]> = d.points.iter().map(|p| [p.x as f64, p.y as f64]).collect();
                        paint_core::selection::polygon_aa(&pts, self.lasso_aa)
                    } else {
                        // прямоугольник — по целым пикселям; щелчок без протяжки снимает выделение
                        let (a, b) = (d.points[0], d.points[1]);
                        let (x0, x1) = (a.x.min(b.x).round() as f64, a.x.max(b.x).round() as f64);
                        let (y0, y1) = (a.y.min(b.y).round() as f64, a.y.max(b.y).round() as f64);
                        if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
                            paint_core::tile::MaskMap::new()
                        } else {
                            paint_core::selection::rect(x0, y0, x1, y1)
                        }
                    };
                    self.apply_selection(&area, d.mode);
                }
            }
        } else if self.tool == Tool::Picker
            || (alt && self.live.is_none())
        {
            // Щелчок и протяжка: берём свежее положение курсора, чтобы пипетка попадала
            // ровно в пиксель под кончиком, а не в последнее событие окна.
            if response.is_pointer_button_down_on() && !covered {
                if let Some(pos) = cursor.filter(|p| rect.contains(*p)) {
                    let c = to_canvas(pos, self.zoom, self.offset);
                    self.pick_color(c.x, c.y);
                }
            }
        } else if !panning {
            let (pressure, eraser_end) = self.pressure();
            // точка пера — середина пикселя экрана под ним, как в SAI (позиция указателя — угол)
            let half = Vec2::splat(0.5 / self.ppp);
            let point = |p: Pos2, zoom: f32, offset: Vec2| {
                let c = to_canvas(p + half, zoom, offset);
                InputPoint {
                    x: c.x,
                    y: c.y,
                    pressure,
                }
            };
            if pressed && response.hovered() && self.below_min {
                // слабее «минимального нажима» — ждать, пока нажмут сильнее
                self.pending_start = Some(eraser_end);
            } else if self.line_plot.is_some() && response.double_clicked() {
                self.finish_plot();
            } else if pressed && response.hovered() {
                if let Some(pos) = pointer {
                    self.raw_last = Some((pos, pressure));
                    self.begin_stroke(point(pos, self.zoom, self.offset), eraser_end);
                }
            } else if let (Some(er), false, Some(pos)) = (self.pending_start, self.below_min, pointer) {
                self.pending_start = None;
                self.raw_last = Some((pos, pressure));
                self.begin_stroke(point(pos, self.zoom, self.offset), er);
            } else if self.live.is_some() || self.sel_stroke.is_some() || self.mask_stroke.is_some() || self.line_stroke.is_some() || self.line_edit.is_some() || self.shape_drag.is_some() || self.shape_node.is_some() {
                // Сглаживание SAI — среднее последних N точек пера, а планшет шлёт их с постоянной
                // частотой. Windows склеивает движения, пока кадр занят (тяжёлые кисти), — точек
                // меньше, и то же N сглаживает сильнее. Поэтому точки кадра дополняются до 240 в
                // секунду вдоль пройденного пути: сила сглаживания одна на любом инструменте.
                let stabilized = self.live.is_some() || self.sel_stroke.is_some() || self.mask_stroke.is_some() || self.line_stroke.is_some();
                let dt = ui.input(|i| i.unstable_dt).clamp(0.0, 0.25);
                let pts = match self.raw_last {
                    Some(last) if stabilized && !moves.is_empty() => resample_moves(last, &moves, pressure, (dt * 240.0).ceil() as usize),
                    _ => moves.iter().map(|&p| (p, pressure)).collect(),
                };
                if let Some(&(p, pr)) = pts.last() {
                    self.raw_last = Some((p, pr));
                }
                for (pos, pr) in pts {
                    let mut q = point(pos, self.zoom, self.offset);
                    q.pressure = pr;
                    self.continue_stroke(q);
                }
            }
            self.drain_points(Some(Duration::from_millis(25)));
            self.render_line_edit();
            if released {
                self.end_stroke();
            }
        }

        // Показ: только плитки, попавшие в окно.
        let xf = ViewXf::new(rect, self.zoom, self.offset, vang, vflip);
        if !self.wrap_around {
            let pts = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()].map(|p| xf.to_canvas(p));
            let t = |v: f32| (v / TILE as f32).floor() as i32;
            let (x0, x1) = (pts.iter().map(|p| p.x).fold(f32::MAX, f32::min), pts.iter().map(|p| p.x).fold(f32::MIN, f32::max));
            let (y0, y1) = (pts.iter().map(|p| p.y).fold(f32::MAX, f32::min), pts.iter().map(|p| p.y).fold(f32::MIN, f32::max));
            self.view_tiles = Some([t(x0), t(y0), t(x1), t(y1)]);
        } else {
            self.view_tiles = None;
        }
        let holding = self.hold.is_some();
        // проценты масштаба — от пикселей экрана, как в SAI; при 100 % без поворота пиксель
        // холста — пиксель экрана, без размытия
        let shown = self.zoom * self.ppp;
        if self.last_shown == 0.0 || (shown - self.last_shown).abs() > 1e-6 {
            self.last_shown = shown;
            // Любое изменение масштаба считается активным взаимодействием: фоновый
            // предрасчёт пирамиды на это время уступает бюджет кадра интерфейсу.
            self.view_busy_until = Some(Instant::now() + Duration::from_millis(160));
        }
        let tex_mode_before = self.tex_mode;
        let options = self.update_tex_mode(shown, vang);
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        // уровень детализации — по главному виду (плавающий показывает те же плитки)
        let level_changed = if self.drawing_view == 0 { self.pick_level(shown) } else { false };
        if level_changed && (self.gpu_live_active || self.gpu_live_hold) {
            // Смена LOD при GPU-показе: старые GPU-плитки и CPU-тень несовместимы с новым
            // уровнем — сбрасываем их и собираем новый уровень обычным путём.
            self.gpu_live_reset();
            self.clear_gpu_overlays();
            gpu_live::invalidate_tiles();
            self.level_maps.clear();
            self.display.clear();
            self.disp_evicted.clear();
            self.disp_fallback = None;
            self.queue.clear();
            self.queued.clear();
            self.filled_view = None;
            self.refill_view = true;
        } else if self.tex_mode != tex_mode_before && (self.gpu_live_active || self.gpu_live_hold) {
            // Сменился режим фильтрации (порог масштаба) — GPU-текстуры с ним не совместимы,
            // возвращаем показ CPU и пересчитываем устаревшие видимые плитки.
            self.gpu_live_release_to_cpu();
        }
        // всё, что видно и ещё не сведено, — в очередь (панорама, смена уровня, правки)
        self.fill_view_queue();
        if self.open_burst {
            // Открытие файла/вкладки: сводим весь видимый холст до первой отрисовки,
            // чтобы кадр появился целиком, а не полосами плиток по мере готовности.
            self.open_burst = false;
            self.render_pending_ex(Duration::from_millis(200), false);
            self.fill_view_queue();
        }
        if self.gpu_live_hold && !self.gpu_live_active && !self.queue.is_empty() {
            // Панорама открыла ещё не сведённые CPU-плитки: снимаем GPU-показ, обычный путь
            // догонит и устаревшие ключи, и новые.
            self.gpu_live_release_to_cpu();
            self.fill_view_queue();
        }
        // Уровень сменился прямо в этом кадре (быстрое колесо): если полноразмерные
        // плитки уже в кэше, собираем новый уровень здесь же до отрисовки — иначе
        // следующий кадр колеса снова сменит уровень, а на экране останется пустое
        // место за пределами прежнего окна и растянутая подложка.
        if level_changed {
            // Только очередь нового вида: фоновую пирамиду в кадре колеса не строим.
            self.render_pending_ex(Duration::from_millis(10), false);
            self.fill_view_queue();
        }
        // прежний уровень больше не нужен, когда видимое нового готово целиком
        if self.disp_fallback.is_some() && !self.visible_pending() && self.view_disp_ready() {
            self.disp_fallback = None;
        }
        // выброшенные ради памяти плитки снова в виду — пересчитать
        if !self.disp_evicted.is_empty() {
            if let Some([x0, y0, x1, y1]) = self.view_tiles {
                let span = DT << self.disp_level;
                let back: Vec<(i32, i32)> = self.disp_evicted.iter().copied().filter(|&(dx, dy)| (dx + 1) * span > x0 * TILE && dx * span <= (x1 + 1) * TILE && (dy + 1) * span > y0 * TILE && dy * span <= (y1 + 1) * TILE).collect();
                for dk in back {
                    self.disp_evicted.remove(&dk);
                    let per = SUB << self.disp_level;
                    let keys: Vec<Key> = (0..per).flat_map(|j| (0..per).map(move |i| (dk.0 * per + i, dk.1 * per + j))).collect();
                    self.invalidate(keys);
                }
            }
        }
        // больше нормы экранных плиток — выбросить далёкие от вида
        if self.display.len() > DISPLAY_BUDGET && self.view_tiles.is_some() {
            let per = SUB << self.disp_level;
            let far: Vec<(i32, i32)> = self.display.keys().copied().filter(|&(dx, dy)| !self.near_view((dx * per, dy * per)) && !self.near_view(((dx + 1) * per - 1, (dy + 1) * per - 1))).collect();
            for dk in far {
                self.display.remove(&dk);
                self.disp_evicted.insert(dk);
            }
        }
        let gpu_cb = if self.gpu_live_active {
            self.gpu_live_sync(options)
        } else {
            self.gpu_live_prewarm();
            false
        };
        if gpu_cb {
            painter.add(gpu_live::callback_shape());
        }
        // бесшовный режим — холст и восемь его копий вокруг
        let copies: Vec<(f32, f32)> = if self.wrap_around {
            [-1.0, 0.0, 1.0].into_iter().flat_map(|kx| [-1.0, 0.0, 1.0].map(|ky| (kx * w, ky * h))).collect()
        } else {
            vec![(0.0, 0.0)]
        };
        if !self.wrap_around {
            draw_canvas_shadow(&painter, xf, w, h);
        }
        for &(ox, oy) in &copies {
            painter.add(egui::Shape::convex_polygon(
                [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| xf.to_screen(Vec2::new(x + ox, y + oy))).to_vec(),
                Color32::WHITE,
                egui::Stroke::NONE,
            ));
        }
        // Подложка: сначала целая плиточная карта грубого уровня (если уже загружены
        // все её текстуры) — она закрывает весь холст, пока новые плитки догружаются
        // порциями; поверх неё — прежний уровень в старом окне (он резче).
        let fallback_active = self.disp_fallback.is_some();
        let cover_level: Option<u32> = if fallback_active {
            let (ww, hh) = (self.doc.width as i64, self.doc.height as i64);
            let mut best: Option<u32> = None;
            for (&lv, m) in &self.level_maps {
                if m.is_empty() {
                    continue;
                }
                let s = (DT as i64) << lv;
                let n = ((ww + s - 1) / s).max(1) * ((hh + s - 1) / s).max(1);
                if m.len() as i64 != n || !m.values().all(|t| t.texture.is_some()) {
                    continue;
                }
                if best.is_none_or(|b| lv < b) {
                    best = Some(lv);
                }
            }
            best
        } else {
            None
        };
        let mut underlays: Vec<u32> = Vec::with_capacity(2);
        if fallback_active {
            if let Some(c) = cover_level {
                underlays.push(c);
            }
            if let Some(fl) = self.disp_fallback {
                if cover_level != Some(fl) {
                    underlays.push(fl);
                }
            }
        }
        for fl in underlays {
            if let Some(fb) = self.level_maps.get(&fl) {
                let span = (DT << fl) as f32;
                for (&(dx, dy), tile) in fb {
                    let Some(t) = &tile.texture else { continue };
                    let (tx, ty) = (dx as f32 * span, dy as f32 * span);
                    let part = Vec2::new((w - tx).min(span), (h - ty).min(span));
                    let (u, v) = (part.x / span, part.y / span);
                    for &(ox, oy) in &copies {
                        let quad = [(0.0, 0.0), (u, 0.0), (u, v), (0.0, v)].map(|(a, b): (f32, f32)| xf.to_screen(Vec2::new(tx + ox + a * span, ty + oy + b * span)));
                        if !Rect::from_points(&quad).intersects(rect) {
                            continue;
                        }
                        let mut mesh = egui::Mesh::with_texture(t.id());
                        for (i, (a, b)) in [(0.0, 0.0), (u, 0.0), (u, v), (0.0, v)].into_iter().enumerate() {
                            mesh.vertices.push(egui::epaint::Vertex { pos: quad[i], uv: Pos2::new(a, b), color: Color32::WHITE });
                        }
                        mesh.add_triangle(0, 1, 2);
                        mesh.add_triangle(0, 2, 3);
                        painter.add(egui::Shape::mesh(mesh));
                    }
                }
            }
        }
        let span = (DT << self.disp_level) as f32;
        let draw_level = self.disp_level;
        let (doc_w, doc_h) = (self.doc.width as i32, self.doc.height as i32);
        // Подложка видна, пока не все плитки нового получили текстуры: новые текстуры
        // грузим порциями за кадр. Без полной подложки (холодный старт) не откладываем,
        // иначе на экране были бы пустые плитки.
        let defer_uploads = fallback_active && cover_level.is_some();
        const MAX_NEW_TILE_TEXTURES: usize = 8;
        let mut new_tex_uploads = 0usize;
        // Смена только фильтра (содержимое плитки уже актуально) не обязана перезагружать
        // все видимые текстуры в одном кадре: старый фильтр показывает те же пиксели,
        // а обновление растягиваем на несколько кадров. Для точных 100 % держим выше
        // бюджет, чтобы чёткость включалась почти сразу.
        let exact_pixel = (shown - 1.0).abs() < 1e-4 && vang == 0.0;
        let max_option_reuploads = if exact_pixel {
            24
        } else if options == egui::TextureOptions::NEAREST {
            16
        } else {
            8
        };
        let mut option_reuploads = 0usize;
        let gpu_pinned = self.gpu_live_active || self.gpu_live_hold;
        for (&(dx, dy), tile) in self.display.iter_mut() {
            let (tx, ty) = (dx as f32 * span, dy as f32 * span);
            let shown_at: Vec<(f32, f32)> = copies
                .iter()
                .copied()
                .filter(|&(ox, oy)| {
                    let quad = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
                        .map(|(a, b): (f32, f32)| xf.to_screen(Vec2::new(tx + ox + a * span, ty + oy + b * span)));
                    Rect::from_points(&quad).intersects(rect)
                })
                .collect();
            if shown_at.is_empty() {
                continue;
            }
            // Новая экранная плитка (текстуры ещё нет) на любом уровне показывается только
            // целиком: иначе на экране видны прозрачные куски и «загрузка по плиткам».
            // Уже показанная плитка при обновлении остаётся на экране старой текстурой.
            if tile.texture.is_none() && tile.gpu.is_none() && !Self::tile_ready(tile, (dx, dy), draw_level, doc_w, doc_h) {
                continue;
            }
            if tile.texture.is_none() && tile.gpu.is_none() && defer_uploads && new_tex_uploads >= MAX_NEW_TILE_TEXTURES {
                continue;
            }
            // больше половины кусочков изменилось — одна загрузка целиком дешевле многих мелких
            let full = tile.texture.is_none() || tile.options != Some(options) || tile.dirty.count_ones() > (SUB * SUB / 2) as u32;
            // пересчёт всего холста: прежняя текстура, пока видимое не готово
            let held = holding && tile.texture.is_some() && tile.options == Some(options);
            if !held && (full || tile.dirty != 0) {
                let existed = tile.texture.is_some();
                let opts_only = existed && tile.dirty == 0 && tile.options != Some(options);
                let defer_opt = opts_only && option_reuploads >= max_option_reuploads;
                if !defer_opt {
                let t0 = Instant::now();
                let creating = tile.texture.is_none();
                match &mut tile.texture {
                    // изменились отдельные кусочки — только они (в 16 раз меньше данных на видеокарту)
                    Some(t) if !full => {
                        let n = TILE as usize;
                        for k in 0..(SUB * SUB) as usize {
                            if tile.dirty & (1 << k) == 0 {
                                continue;
                            }
                            let (sx, sy) = ((k % SUB as usize) * n, (k / SUB as usize) * n);
                            let pixels: Vec<Color32> = (0..n).flat_map(|y| tile.pixels[(sy + y) * DT as usize + sx..][..n].iter().copied()).collect();
                            t.set_partial([sx, sy], egui::ColorImage { size: [n, n], pixels }, options);
                        }
                    }
                    Some(t) => t.set(egui::ColorImage { size: [DT as usize, DT as usize], pixels: tile.pixels.clone() }, options),
                    None => {
                        tile.texture = Some(ui.ctx().load_texture(
                            format!("tile-l{draw_level}-{dx}-{dy}"),
                            egui::ColorImage { size: [DT as usize, DT as usize], pixels: tile.pixels.clone() },
                            options,
                        ))
                    }
                }
                if creating {
                    new_tex_uploads += 1;
                }
                if opts_only {
                    option_reuploads += 1;
                }
                tile.dirty = 0;
                tile.options = Some(options);
                if let Some(s) = &self.frame_stats {
                    s.borrow_mut().upload += t0.elapsed().as_secs_f32() * 1000.0;
                }
                }
            }
            if tile.gpu.is_some()
                && !gpu_pinned
                && tile.texture.is_some()
                && tile.dirty == 0
                && Self::tile_ready(tile, (dx, dy), draw_level, doc_w, doc_h)
            {
                // CPU-тень догнала GPU-показ: возвращаем плитку обычной текстуре.
                tile.gpu = None;
            }
            let tex_id = if let Some(g) = &tile.gpu { Some(g.id) } else { tile.texture.as_ref().map(|t| t.id()) };
            if let Some(tex_id) = tex_id {
                // Край холста внутри плитки: показываем только часть до границы.
                let part = Vec2::new((w - tx).min(span), (h - ty).min(span));
                let (u, v) = (part.x / span, part.y / span);
                for &(x0, y0) in &shown_at {
                    let (x0, y0) = (tx + x0, ty + y0);
                    let mut mesh = egui::Mesh::with_texture(tex_id);
                    for (a, b) in [(0.0, 0.0), (u, 0.0), (u, v), (0.0, v)] {
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: xf.to_screen(Vec2::new(x0 + a * span, y0 + b * span)),
                            uv: Pos2::new(uv.min.x + a, uv.min.y + b),
                            color: Color32::WHITE,
                        });
                    }
                    mesh.add_triangle(0, 1, 2);
                    mesh.add_triangle(0, 2, 3);
                    painter.add(egui::Shape::mesh(mesh));
                }
            }
        }
        if self.ruler.visible && !self.ruler.placed {
            // новый или открытый холст — линейка встаёт посреди вида
            self.reset_ruler();
        }
        if self.pixel_grid && shown >= 8.0 {
            draw_pixel_grid(&painter, xf, rect, w, h);
        }
        // оси симметрии — пунктиром
        let axis = egui::Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(60, 140, 230, 200));
        if self.symmetry == 4 {
            // по кругу: оси (с отражением) или границы частей (без) — от центра до края холста
            let [cx, cy] = self.sym_center.unwrap_or([w / 2.0, h / 2.0]);
            let reach = w.max(h) * 1.5;
            let n = self.sym_n.clamp(1, 20) as usize;
            let rays = if self.sym_mirror { 2 * n } else { n };
            for k in 0..rays {
                let t = self.sym_angle.to_radians() + std::f32::consts::TAU * k as f32 / rays as f32;
                let end = Vec2::new(cx + t.sin() * reach, cy - t.cos() * reach);
                painter.extend(egui::Shape::dashed_line(&[xf.to_screen(Vec2::new(cx, cy)), xf.to_screen(end)], axis, 6.0, 4.0));
            }
            painter.circle_stroke(xf.to_screen(Vec2::new(cx, cy)), 4.0, axis);
        }
        if self.symmetry < 4 && self.symmetry & 1 != 0 {
            painter.extend(egui::Shape::dashed_line(&[xf.to_screen(Vec2::new(w / 2.0, 0.0)), xf.to_screen(Vec2::new(w / 2.0, h))], axis, 6.0, 4.0));
        }
        if self.symmetry < 4 && self.symmetry & 2 != 0 {
            painter.extend(egui::Shape::dashed_line(&[xf.to_screen(Vec2::new(0.0, h / 2.0)), xf.to_screen(Vec2::new(w, h / 2.0))], axis, 6.0, 4.0));
        }
        self.draw_ruler(&painter, xf, ctrl);
        self.s3d_overlay(&painter, xf);
        self.puppet_overlay(&painter, xf);
        self.draw_text_box(&painter, xf);
        self.draw_line_nodes(&painter, xf);
        // Граница выделения («бегущие муравьи») и выделение, которое сейчас тянут.
        if self.sel_dirty {
            self.sel_outline = self.doc.selection.outline();
            self.sel_dirty = false;
        }
        let to_screen = |x: f32, y: f32| xf.to_screen(Vec2::new(x, y));
        if self.show_selection && !self.sel_outline.is_empty() {
            let phase = (self.started.elapsed().as_millis() / 300).is_multiple_of(2);
            let (a, b) = if phase { (Color32::BLACK, Color32::WHITE) } else { (Color32::WHITE, Color32::BLACK) };
            let mut shapes = Vec::new();
            for seg in &self.sel_outline {
                let p0 = to_screen(seg[0].0 as f32, seg[0].1 as f32);
                let p1 = to_screen(seg[1].0 as f32, seg[1].1 as f32);
                if !rect.intersects(Rect::from_two_pos(p0, p1).expand(1.0)) {
                    continue;
                }
                painter.line_segment([p0, p1], egui::Stroke::new(1.0_f32, a));
                shapes.extend(egui::Shape::dashed_line(&[p0, p1], egui::Stroke::new(1.0_f32, b), 4.0, 4.0));
            }
            painter.extend(shapes);
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
        if let Some(d) = &self.sel_drag {
            let pts: Vec<Pos2> = if self.tool == Tool::Lasso || d.fill {
                d.points.iter().map(|p| to_screen(p.x, p.y)).collect()
            } else {
                let (a, b) = (d.points[0], d.points[1]);
                vec![to_screen(a.x, a.y), to_screen(b.x, a.y), to_screen(b.x, b.y), to_screen(a.x, b.y), to_screen(a.x, a.y)]
            };
            painter.add(egui::Shape::line(pts.clone(), egui::Stroke::new(1.0_f32, Color32::WHITE)));
            painter.extend(egui::Shape::dashed_line(&pts, egui::Stroke::new(1.0_f32, Color32::BLACK), 4.0, 4.0));
        }
        // Многоугольное лассо: вершины и линия к курсору.
        if let Some(d) = &self.sel_poly {
            let mut pts: Vec<Pos2> = d.points.iter().map(|p| to_screen(p.x, p.y)).collect();
            if let Some(h) = ui.input(|i| i.pointer.hover_pos()) {
                pts.push(h);
            }
            painter.add(egui::Shape::line(pts.clone(), egui::Stroke::new(1.0_f32, Color32::WHITE)));
            painter.extend(egui::Shape::dashed_line(&pts, egui::Stroke::new(1.0_f32, Color32::BLACK), 4.0, 4.0));
        }
        // Градиент до OK: линия от начала к концу и кружок на конце (как в SAI).
        if let Some(e) = &self.gradient {
            let a = to_screen(e.g.from[0] as f32, e.g.from[1] as f32);
            let b = to_screen(e.g.to[0] as f32, e.g.to[1] as f32);
            for (w, c) in [(3.0_f32, Color32::WHITE), (1.0, Color32::from_gray(90))] {
                painter.line_segment([a, b], egui::Stroke::new(w, c));
                painter.circle_stroke(b, 5.0, egui::Stroke::new(w, c));
                painter.circle_stroke(a, 2.5, egui::Stroke::new(w, c));
            }
        }
        // Мазок пера или ластика выделения — полупрозрачная полоса по пути.
        if let Some((s, path)) = &self.sel_stroke {
            let width = (s.params.size * self.zoom).max(1.0);
            let color = if self.sel_eraser() { Color32::from_rgba_unmultiplied(220, 60, 60, 110) } else { Color32::from_rgba_unmultiplied(60, 110, 230, 110) };
            let pts: Vec<Pos2> = path.iter().map(|p| to_screen(p.x, p.y)).collect();
            if pts.len() == 1 {
                painter.circle_filled(pts[0], width / 2.0, color);
            } else {
                painter.add(egui::Shape::line(pts, egui::Stroke::new(width, color)));
            }
        }
        // Мазок пера на слое контура — тонкая линия по пути, пока перо не поднято.
        if let Some(pts) = &self.line_stroke {
            let c = self.color();
            let width = (self.brushes[self.brush].params.size * self.zoom).max(1.0);
            let line: Vec<Pos2> = pts.iter().map(|p| to_screen(p.at[0] as f32, p.at[1] as f32)).collect();
            if line.len() > 1 {
                painter.add(egui::Shape::line(line, egui::Stroke::new(width, Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 160))));
            }
        }
        // Точки «Линии» и «Кривой»; последний отрезок идёт за указателем.
        if let Some((path, pts)) = self.line_plot.as_ref().filter(|(path, _)| *path == self.selected) {
            let mut all = pts.clone();
            if let Some(h) = painter.ctx().pointer_hover_pos() {
                let q = to_canvas(h, self.zoom, self.offset);
                all.push([q.x as f64, q.y as f64]);
            }
            let shap = self.doc.layer(path).and_then(|l| l.vector.as_ref()).is_some_and(|v| &v.kind == b"shap");
            let smooth = shap || self.line_tool == LineTool::Curve;
            let nodes: Vec<_> = paint_formats::linework::plot_nodes(&all, smooth, shap).iter().map(|n| n.node).collect();
            let stroke = egui::Stroke::new(1.0_f32, Color32::from_rgb(220, 110, 210));
            let s = |q: [f64; 2]| to_screen(q[0] as f32, q[1] as f32);
            for seg in paint_core::vector::segments(&nodes, shap) {
                painter.add(egui::epaint::CubicBezierShape::from_points_stroke(seg.map(s), false, Color32::TRANSPARENT, stroke));
            }
            for q in pts {
                painter.circle_filled(s(*q), 3.0, Color32::from_rgb(40, 200, 60));
            }
        }
        // Фигура, которую тянут на слое фигур.
        if let Some((a, b)) = self.shape_drag {
            use paint_formats::linework::ShapeKind;
            let (x0, x1, y0, y1) = (a.x.min(b.x), a.x.max(b.x), a.y.min(b.y), a.y.max(b.y));
            let pts: Vec<Pos2> = match self.shape_kind {
                ShapeKind::Rectangle => vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)],
                ShapeKind::Triangle => vec![((x0 + x1) / 2.0, y0), (x1, y1), (x0, y1), ((x0 + x1) / 2.0, y0)],
                ShapeKind::Ellipse => (0..=48)
                    .map(|i| {
                        let t = i as f32 / 48.0 * std::f32::consts::TAU;
                        ((x0 + x1) / 2.0 + (x1 - x0) / 2.0 * t.cos(), (y0 + y1) / 2.0 + (y1 - y0) / 2.0 * t.sin())
                    })
                    .collect(),
            }
            .into_iter()
            .map(|(x, y)| to_screen(x, y))
            .collect();
            painter.add(egui::Shape::line(pts.clone(), egui::Stroke::new(1.0_f32, Color32::WHITE)));
            painter.extend(egui::Shape::dashed_line(&pts, egui::Stroke::new(1.0_f32, Color32::BLACK), 4.0, 4.0));
        }
        // Рамка трансформации с ручками.
        if let Some(t) = &self.transform {
            let c = t.corners();
            let pts: Vec<Pos2> = [c[0], c[1], c[2], c[3], c[0]].iter().map(|w| to_screen(w.x, w.y)).collect();
            painter.add(egui::Shape::line(pts.clone(), egui::Stroke::new(1.0_f32, Color32::WHITE)));
            painter.extend(egui::Shape::dashed_line(&pts, egui::Stroke::new(1.0_f32, Color32::BLACK), 4.0, 4.0));
            // линии сетки деформации — голубым, как в SAI
            if let Some(g) = &t.grid {
                let blue = egui::Stroke::new(1.0_f32, Color32::from_rgb(90, 170, 250));
                for line in g.guide_lines(8) {
                    let pts: Vec<Pos2> = line.iter().map(|p| to_screen(p[0] as f32, p[1] as f32)).collect();
                    painter.add(egui::Shape::line(pts, blue));
                }
            }
            for (_, w) in t.handle_points() {
                let c = to_screen(w.x, w.y);
                let hr = Rect::from_center_size(c, Vec2::splat(7.0));
                painter.rect_filled(hr, 0.0, Color32::WHITE);
                painter.rect_stroke(hr, 0.0, egui::Stroke::new(1.0_f32, Color32::BLACK));
            }
        }
        // Кружок и пипетку рисуем в самом конце кадра (`paint_cursor_end`), когда пересчёт
        // плиток и панели уже позади: здесь только запоминаем, где их показать. Если рисовать
        // тут, круг уходит вперёд на всю оставшуюся работу кадра и отстаёт от пера.
        let cursor = self.fresh_cursor(ui.ctx(), rect, pointer, touch_moves.last().copied());
        let picking = !panning && (self.tool == Tool::Picker || (alt && self.live.is_none()));
        let on_canvas = cursor.filter(|p| rect.contains(*p));
        // При панораме (пробел/средняя кнопка/«Рука») курсор остаётся системным: кружок
        // кисти здесь не нужен, а прятать стрелку на время перетаскивания холста — мешает.
        if on_canvas.is_some() && !panning {
            self.cursor_end = Some(CursorEnd { rect, pointer, touch: touch_moves.last().copied(), picking });
        }
        // Любое изменение размера (полоса в панели, [ ], меню диапазона) включает кружок
        // в центре холста: во время правки указатель стоит на полосе, а не на холсте.
        let brush = self.brush;
        let size = self.brushes[brush].params.size;
        if brush == self.size_seen_brush {
            if (size - self.size_seen).abs() > 0.01 {
                self.size_seen = size;
                self.size_preview = Some(Instant::now());
            }
        } else {
            self.size_seen_brush = brush;
            self.size_seen = size;
        }
        // Размер правят полосой в панели — указатель не на холсте, кружок кисти не рисуется;
        // тогда настоящий размер показывается кружком в центре области холста.
        if on_canvas.is_none() {
            self.paint_size_preview(ui.ctx(), &painter, rect);
        }
        // Допуск при протяжке палочки или заливки — число рядом с курсором.
        if self.tol_drag.is_some() {
            if let Some(pos) = pointer.filter(|p| rect.contains(*p)) {
                let text = format!("{}: {}", tr("Допуск"), self.wand_tolerance);
                let galley = ui.fonts(|f| f.layout_no_wrap(text, egui::FontId::proportional(14.0), Color32::WHITE));
                let at = pos + Vec2::new(18.0, 14.0);
                let bg = Rect::from_min_size(at, galley.size() + Vec2::new(10.0, 6.0));
                painter.rect_filled(bg, 5.0, Color32::from_rgba_unmultiplied(20, 20, 20, 210));
                painter.rect_stroke(bg, 5.0, egui::Stroke::new(1.0_f32, Color32::from_gray(120)));
                painter.galley(at + Vec2::new(5.0, 3.0), galley, Color32::WHITE);
            }
        }
    }
}

/// Курсор-пипетка: трубка под 45°, острый кончик ровно в `tip` — в точке, где берётся цвет.
/// Рисуется белой подложкой и тёмной трубкой, чтобы читался и на светлом, и на тёмном.
fn draw_eyedropper(painter: &egui::Painter, tip: Pos2, bounds: Rect) {
    const K: f32 = 0.707_106_77;
    let (mut dx, mut dy) = (K, -K);
    // у правого/верхнего края разворачиваем трубку внутрь окна, кончик остаётся на месте
    if tip.x + 34.0 > bounds.right() {
        dx = -dx;
    }
    if tip.y - 34.0 < bounds.top() {
        dy = -dy;
    }
    let d = Vec2::new(dx, dy);
    let n = Vec2::new(-dy, dx);
    let dark = Color32::from_gray(40);
    let mid = Color32::from_gray(78);
    // остриё: белая обводка и тёмная внутренность, вершина — точно в точке взятия цвета
    let base = tip + d * 6.6;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, base + n * 3.9, base - n * 3.9],
        Color32::WHITE,
        egui::Stroke::NONE,
    ));
    painter.add(egui::Shape::convex_polygon(
        vec![tip, base + n * 2.6, base - n * 2.6],
        dark,
        egui::Stroke::NONE,
    ));
    // трубка
    let (s0, s1) = (tip + d * 5.7, tip + d * 19.0);
    painter.line_segment([s0, s1], egui::Stroke::new(7.6_f32, Color32::WHITE));
    painter.line_segment([s0, s1], egui::Stroke::new(4.2_f32, dark));
    // обойма
    let c = tip + d * 18.3;
    painter.line_segment([c + n * 4.7, c - n * 4.7], egui::Stroke::new(5.8_f32, Color32::WHITE));
    painter.line_segment([c + n * 3.4, c - n * 3.4], egui::Stroke::new(2.6_f32, mid));
    // груша
    let b = tip + d * 24.6;
    painter.circle_filled(b, 5.9, Color32::WHITE);
    painter.circle_filled(b, 4.3, mid);
    painter.circle_stroke(b, 4.3, egui::Stroke::new(1.0_f32, dark));
    // блик на груше
    painter.circle_filled(b + n * -1.4 + d * -1.0, 1.25, Color32::from_rgba_unmultiplied(255, 255, 255, 200));
}

impl PaintApp {
    /// Забрать копию восстановления в текущий документ. Файлы копии удаляются
    /// только после успешной загрузки, чтобы при ошибке можно было повторить.
    fn restore_recovery(&mut self, entry: &new_canvas::RecoveryEntry) -> bool {
        match paint_formats::sai2_doc::load(&entry.file) {
            Ok(loaded) => {
                self.stop_recording();
                self.willow_drop_session();
                self.doc = loaded.document;
                self.file = (!entry.original.is_empty()).then(|| PathBuf::from(&entry.original));
                self.dirty = true;
                self.selected = first_raster(&self.doc.layers).unwrap_or_default();
                self.fit_pending = true;
                self.invalidate_all();
                self.status = String::from(&keys::hint(tr("Работа восстановлена — сохраните её (Ctrl+S)")));
                remove_recovery_entry(entry);
                self.recovery.retain(|e| e.file != entry.file);
                self.recovery_strip.forget(&entry.file);
                self.show_new = false;
                // восстановленная работа — это уже работа: панель пресетов появляется с ней
                if self.startup_new {
                    self.presets_ui.open = true;
                }
                self.startup_new = false;
                true
            }
            Err(e) => {
                self.status = trf("Не удалось восстановить: {0}", &[&e]);
                false
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.show_keys {
            let mut open = true;
            let mut reset = false;
            crate::sai_ui::dialog(tr("Клавиши")).open(&mut open).resizable(true).default_height(480.0).show(ctx, |ui| {
                ui.label(tr("Нажмите на клавишу действия, затем новое сочетание (Esc — отмена)."));
                ui.horizontal(|ui| {
                    ui.label(tr("Поиск:"));
                    ui.add(egui::TextEdit::singleline(&mut self.keys_filter).desired_width(200.0));
                });
                ui.label(egui::RichText::new(tr("Свою клавишу инструмента сетки задают в его «Свойствах…» (правый щелчок по инструменту).")).small().weak());
                let filter = self.keys_filter.to_lowercase();
                egui::ScrollArea::vertical().id_salt("keys_list").max_height(420.0).show(ui, |ui| {
                    egui::Grid::new("keys").num_columns(2).striped(true).show(ui, |ui| {
                        for (a, _, name, _) in keys::ALL {
                            if !filter.is_empty() && !tr(name).to_lowercase().contains(&filter) {
                                continue;
                            }
                            ui.label(tr(name));
                            let text = if self.key_capture == Some(a) {
                                tr("нажмите сочетание…").to_string()
                            } else {
                                self.keymap.get(&a).copied().flatten().map_or_else(|| "—".to_string(), |b| b.label())
                            };
                            ui.horizontal(|ui| {
                                if ui.button(text).clicked() {
                                    self.key_capture = Some(a);
                                }
                                if ui.small_button("×").on_hover_text(tr("Убрать клавишу")).clicked() {
                                    self.keymap.insert(a, None);
                                }
                            });
                            ui.end_row();
                        }
                    });
                });
                if ui.button(tr("Как в SAI (по умолчанию)")).clicked() {
                    reset = true;
                }
            });
            if reset {
                self.keymap = keys::defaults();
            }
            if !open {
                self.show_keys = false;
                self.key_capture = None;
            }
        }
        // градиент применяется, если сменили инструмент или слой; лассо без инструмента — отменяется
        if self.gradient.as_ref().is_some_and(|e| self.tool != Tool::Brush || self.kind() != ToolKind::Gradient || e.path != self.selected) {
            self.finish_gradient(true);
        }
        self.update_gradient();
        // брошенные точки «Линии» и «Кривой»: сменили слой или инструмент
        let plotting = self.tool == Tool::Brush && self.doc.layer(&self.selected).and_then(|l| l.vector.as_ref()).is_some_and(|v| if &v.kind == b"shap" { self.shape_tool == ShapeTool::Curve } else { matches!(self.line_tool, LineTool::Line | LineTool::Curve) });
        if self.line_plot.as_ref().is_some_and(|(path, _)| !plotting || *path != self.selected) {
            self.line_plot = None;
        }
        if self.line_tool_brush != self.brush {
            self.line_tool_brush = self.brush;
            match self.brushes.get(self.brush).map_or(0, |b| b.line_tool) {
                1 => self.line_tool = LineTool::Pen,
                2 => self.line_tool = LineTool::Line,
                3 => self.line_tool = LineTool::Curve,
                _ => {}
            }
        }
        let fill_poly = self.tool == Tool::Brush && self.kind() == ToolKind::LassoFill && self.lassofill.shape != 0;
        if self.sel_poly.as_ref().is_some_and(|d| !(if d.fill { fill_poly } else { self.tool == Tool::Lasso && self.lasso_polygon })) {
            self.sel_poly = None;
        }
        if self.sel_drag.as_ref().is_some_and(|d| d.fill)
            && !(self.tool == Tool::Brush && matches!(self.kind(), ToolKind::LassoFill | ToolKind::EncloseFill))
        {
            self.sel_drag = None;
        }
        if let Some(i) = self.close_ask {
            let name = match self.tabs.get(i) {
                Some(Some(t)) => t.title(),
                _ => self.file_name(),
            };
            let mut choice = self.close_key.take();
            // Большая панель в духе SAI 2: тёмная рамка с заголовком, светлое тело,
            // сообщение в две строки, разделитель и три крупные кнопки «Да / Нет / Отмена».
            // Все размеры — физические пиксели макета SAI 2 (712×244 и т. д.), поэтому
            // переводятся в логические точки egui делением на масштаб экрана.
            let s = 1.0 / ctx.pixels_per_point().max(0.1);
            let body_w = 692.0_f32 * s;
            let body_h = 188.0_f32 * s;
            let fg = sai_ui::ink();
            crate::sai_ui::dialog(tr("Подтверждение сохранения"))
                .id(egui::Id::new("close_ask_panel"))
                .collapsible(false)
                .resizable(false)
                .top_frame()
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .padding(egui::Margin::same(0.0))
                .min_width(body_w)
                .max_width(body_w)
                .show(ctx, |ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(body_w, body_h), egui::Sense::hover());
                    let p = ui.painter().clone();
                    let font = egui::FontId::proportional(24.5 * s);
                    let g1 = p.layout_no_wrap(trf("«{0}» не сохранён.", &[&name]), font.clone(), fg);
                    let g2 = p.layout_no_wrap(tr("Сохранить перед закрытием холста?").to_string(), font, fg);
                    p.galley(Pos2::new(rect.left() + 32.0 * s, rect.top() + 40.0 * s - g1.size().y * 0.5), g1, fg);
                    p.galley(Pos2::new(rect.left() + 32.0 * s, rect.top() + 76.0 * s - g2.size().y * 0.5), g2, fg);
                    // разделитель над кнопками
                    p.hline(rect.x_range(), rect.top() + 114.0 * s, egui::Stroke::new(1.0_f32 * s, sai_ui::gray(208)));
                    // три крупные кнопки 200×41 с зазором 16
                    for (k, label) in [
                        (CloseAnswer::Save, tr("Да (Y)")),
                        (CloseAnswer::Discard, tr("Нет (N)")),
                        (CloseAnswer::Cancel, tr("Отмена (C)")),
                    ] {
                        let idx = match k {
                            CloseAnswer::Save => 0.0,
                            CloseAnswer::Discard => 1.0,
                            CloseAnswer::Cancel => 2.0,
                        };
                        let r = egui::Rect::from_min_size(Pos2::new(rect.left() + (30.0 + idx * 216.0) * s, rect.top() + 127.0 * s), Vec2::new(200.0 * s, 41.0 * s));
                        if close_panel_button(ui, r, label, s) {
                            choice = Some(k);
                        }
                    }
                });
            match choice {
                Some(CloseAnswer::Discard) => {
                    self.close_ask = None;
                    self.close_key = None;
                    self.close_tab(i);
                    self.close_all_step();
                }
                Some(CloseAnswer::Cancel) => {
                    self.close_ask = None;
                    self.close_key = None;
                    self.closing_all = false;
                }
                Some(CloseAnswer::Save) => {
                    self.close_ask = None;
                    self.close_key = None;
                    self.close_and_save(i);
                }
                None => {}
            }
        }
        self.poll_close_save();
        let mut bg_done = None;
        if let Some(c) = self.bg_color_edit.as_mut() {
            let mut open = true;
            crate::sai_ui::dialog(tr("Цвет фона холста")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                let mut col = Color32::from_rgb(c[0], c[1], c[2]);
                if egui::color_picker::color_picker_color32(ui, &mut col, egui::color_picker::Alpha::Opaque) {
                    *c = [col.r(), col.g(), col.b()];
                }
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() {
                        bg_done = Some(true);
                    }
                });
            });
            if !open {
                bg_done = Some(false);
            }
        }
        if let Some(ok) = bg_done {
            let c = self.bg_color_edit.take().unwrap();
            if ok && c != self.doc.bg_color {
                let code = self.doc.bg_code;
                self.doc.set_background(code, c);
                self.invalidate_all();
                self.dirty = true;
            }
        }
        let mut lp_done = None;
        if let Some((_, name)) = self.layer_props.as_mut() {
            let mut open = true;
            crate::sai_ui::dialog(tr("Свойства слоя")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr("Имя слоя:"));
                    let r = ui.add(egui::TextEdit::singleline(name).desired_width(200.0));
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        lp_done = Some(true);
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() {
                        lp_done = Some(true);
                    }
                });
            });
            if !open {
                lp_done = Some(false);
            }
        }
        if let Some(ok) = lp_done {
            let (path, name) = self.layer_props.take().unwrap();
            let name = name.trim().to_string();
            if ok && !name.is_empty() {
                if let Some(l) = self.doc.layer_mut(&path) {
                    if l.name != name {
                        l.name = name;
                        self.dirty = true;
                    }
                }
            }
        }
        let mut props_done = None;
        let capturing = self.tool_key_capture;
        let mut start_capture = false;
        if let Some((_, name, extra, key)) = self.tool_props.as_mut() {
            let mut open = true;
            crate::sai_ui::dialog(tr("Свойства инструмента")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                egui::Grid::new("toolprops").num_columns(2).show(ui, |ui| {
                    ui.label(tr("Имя:"));
                    ui.add(egui::TextEdit::singleline(name).char_limit(16).desired_width(140.0));
                    ui.end_row();
                    ui.label(tr("Вторая строка:"));
                    ui.add(egui::TextEdit::singleline(extra).char_limit(16).desired_width(140.0));
                    ui.end_row();
                    ui.label(tr("Клавиша:"));
                    ui.horizontal(|ui| {
                        let text = if capturing { tr("нажмите сочетание…").to_string() } else { key.map_or_else(|| "—".to_string(), |b| b.label()) };
                        if ui.button(text).clicked() {
                            start_capture = true;
                        }
                        if ui.small_button("×").on_hover_text(tr("Убрать клавишу")).clicked() {
                            *key = None;
                        }
                    });
                    ui.end_row();
                });
                ui.label(egui::RichText::new(tr("Имя — до 8 знаков, как в SAI; вторая строка видна под ним.")).small().weak());
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() {
                        props_done = Some(true);
                    }
                });
            });
            if !open {
                props_done = Some(false);
            }
        }
        if start_capture {
            self.tool_key_capture = true;
        }
        if let Some(ok) = props_done {
            self.tool_key_capture = false;
            let (i, name, extra, key) = self.tool_props.take().unwrap();
            if let (true, Some(t)) = (ok, self.brushes.get_mut(i)) {
                let name = name.trim().to_string();
                t.custom = (!name.is_empty() && name != tr(t.name)).then_some(name);
                t.extra = extra.trim().to_string();
                t.key = key;
            }
            if ok {
                // клавиша снимается с других инструментов (как у действий)
                if let Some(k) = key {
                    for (j, b) in self.brushes.iter_mut().enumerate() {
                        if j != i && b.key == Some(k) {
                            b.key = None;
                        }
                    }
                }
            }
        }
        let mut outline_finish = None;
        if let Some(d) = self.outline_dialog.as_mut() {
            let mut open = true;
            crate::sai_ui::dialog(tr("Обводка")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                let before = (d.width, d.position, d.canvas_edges, d.preview);
                ui.horizontal(|ui| {
                    ui.label(tr("Ширина:"));
                    ui.spacing_mut().slider_width = 220.0;
                    ui.add(egui::Slider::new(&mut d.width, 1..=25).suffix(" px"));
                });
                ui.horizontal(|ui| {
                    ui.label(tr("Положение:"));
                    ui.radio_value(&mut d.position, 0, tr("Внутри"));
                    ui.radio_value(&mut d.position, 1, tr("По центру"));
                    ui.radio_value(&mut d.position, 2, tr("Снаружи"));
                });
                ui.checkbox(&mut d.canvas_edges, tr("Также по краям холста"));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut d.preview, tr("Предпросмотр"));
                    if ui.button("OK").clicked() {
                        outline_finish = Some(true);
                    }
                });
                if before != (d.width, d.position, d.canvas_edges, d.preview) {
                    d.dirty = true;
                }
            });
            if !open {
                outline_finish = Some(false);
            }
        }
        if let Some(apply) = outline_finish {
            let d = self.outline_dialog.take().unwrap();
            let keys = self.doc.set_layer_pixels(&d.path, d.original.clone());
            self.invalidate(keys);
            self.outline_last = (d.width, d.position, d.canvas_edges);
            if apply {
                let c = self.color();
                let (o, i) = d.spread();
                let keys = self.doc.outline(&d.path, o, i, d.canvas_edges, [c.r(), c.g(), c.b()]);
                self.invalidate(keys);
                self.dirty = true;
                self.thumbs.clear();
            }
        } else if self.outline_dialog.as_ref().is_some_and(|d| d.dirty) {
            let c = self.color();
            let d = self.outline_dialog.as_mut().unwrap();
            d.dirty = false;
            let d = self.outline_dialog.as_ref().unwrap();
            let mut pixels = d.original.clone();
            if d.preview {
                let (o, i) = d.spread();
                let preserve = self.doc.layer(&d.path).is_some_and(|l| l.preserve_opacity);
                pixels.tiles.extend(self.doc.outline_tiles(&d.original, preserve, o, i, d.canvas_edges, [c.r(), c.g(), c.b()]));
            }
            let path = d.path.clone();
            let keys = self.doc.set_layer_pixels(&path, pixels);
            self.invalidate(keys);
        }
        let mut grow_finish = None;
        if let Some(d) = self.grow_dialog.as_mut() {
            let mut open = true;
            crate::sai_ui::dialog(if d.grow { tr("Расширить выделение") } else { tr("Сузить выделение") })
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    let before = (d.n, d.preview);
                    ui.horizontal(|ui| {
                        ui.label(tr("Ширина:"));
                        ui.spacing_mut().slider_width = 220.0;
                        ui.add(egui::Slider::new(&mut d.n, 1..=25).suffix(" px"));
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut d.preview, tr("Предпросмотр"));
                        if ui.button("OK").clicked() {
                            grow_finish = Some(true);
                        }
                    });
                    if before != (d.n, d.preview) {
                        d.dirty = true;
                    }
                });
            if !open {
                grow_finish = Some(false);
            }
        }
        if let Some(apply) = grow_finish {
            let d = self.grow_dialog.take().unwrap();
            self.grow_last = d.n;
            self.doc.selection = d.original;
            if apply {
                self.rec(actions::Step::Grow(d.n, d.grow));
                self.doc.grow_selection_by(d.n, d.grow);
            }
            self.sel_dirty = true;
        } else if let Some(d) = self.grow_dialog.as_mut().filter(|d| d.dirty) {
            d.dirty = false;
            let mut s = d.original.clone();
            if d.preview {
                s.grow_by(d.n, d.grow);
            }
            self.doc.selection = s;
            self.sel_dirty = true;
        }
        let mut finish = None;
        let mut reset = false;
        let busy = self.filter_job.is_some();
        if let Some(f) = self.filter.as_mut() {
            let title = filter_title(f.kind);
            let mut open = true;
            let canvas = (self.doc.width as f64, self.doc.height as f64);
            crate::sai_ui::dialog(title).open(&mut open).collapsible(false).resizable(false).form().top_frame().show(ctx, |ui| {
                let before = f.clone();
                let mut form = crate::dialog_form::Form::new(ui);
                filter_form_ui(&mut form, f, canvas);
                let foot = form.footer(Some(&mut f.preview), true, true, busy);
                if foot.reset {
                    reset = true;
                }
                if foot.confirm {
                    finish = Some(true);
                }
                if form.changed || filter_changed(&before, f) {
                    f.dirty = true;
                }
            });
            if !open {
                finish = Some(false);
            }
        }
        if let Some(apply) = finish {
            self.finish_filter(apply);
        } else if reset {
            // окно открывается заново без прошлых настроек; слой — исходный
            if let Some(kind) = self.filter.as_ref().map(|f| f.kind) {
                self.finish_filter(false);
                self.filter_last = None;
                self.open_filter(kind);
            }
        } else {
            self.poll_filter(ctx);
            if self.filter.as_ref().is_some_and(|f| f.dirty) {
                self.update_filter(ctx);
            }
        }
        let mut apply = None;
        let mut close = false;
        if let Some(d) = self.canvas_dialog.as_mut() {
            let (w, h) = (self.doc.width, self.doc.height);
            let mut open = true;
            crate::sai_ui::dialog(if d.resample { tr("Разрешение холста") } else { tr("Размер холста") })
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(trf("Сейчас: {0}×{1} px", &[&w, &h]));
                    let before = d.size;
                    egui::Grid::new("canvasdlg").num_columns(2).show(ui, |ui| {
                        ui.label(tr("Ширина:"));
                        ui.add(egui::DragValue::new(&mut d.size[0]).range(1..=MAX_SIDE).suffix(" px"));
                        ui.end_row();
                        ui.label(tr("Высота:"));
                        ui.add(egui::DragValue::new(&mut d.size[1]).range(1..=MAX_SIDE).suffix(" px"));
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(&mut d.keep_ratio, tr("Сохранять пропорции"));
                        ui.end_row();
                    });
                    if d.keep_ratio {
                        if d.size[0] != before[0] {
                            d.size[1] = ((d.size[0] as f64 * h as f64 / w as f64).round() as u32).max(1);
                        } else if d.size[1] != before[1] {
                            d.size[0] = ((d.size[1] as f64 * w as f64 / h as f64).round() as u32).max(1);
                        }
                    }
                    ui.horizontal(|ui| {
                        for p in [50u32, 75, 150, 200] {
                            if ui.small_button(format!("{p}%")).clicked() {
                                d.size = [(w * p / 100).max(1), (h * p / 100).max(1)];
                            }
                        }
                    });
                    if d.resample {
                        use paint_core::resample::Mode;
                        let name = |m: Mode| match m {
                            Mode::Nearest => tr("Ближайший"),
                            Mode::Bilinear => tr("Билинейный"),
                            Mode::Bicubic => tr("Бикубический"),
                            Mode::Lanczos2 => tr("Ланцош 2"),
                            Mode::Lanczos3 => tr("Ланцош 3"),
                        };
                        egui::ComboBox::from_label(tr("Способ")).selected_text(name(d.mode)).show_ui(ui, |ui| {
                            for m in [Mode::Nearest, Mode::Bilinear, Mode::Bicubic, Mode::Lanczos2, Mode::Lanczos3] {
                                ui.selectable_value(&mut d.mode, m, name(m));
                            }
                        });
                    } else {
                        ui.label(tr("Привязка рисунка:"));
                        egui::Grid::new("anchor").spacing([2.0, 2.0]).show(ui, |ui| {
                            for ay in 0..3u8 {
                                for ax in 0..3u8 {
                                    let on = d.anchor == (ax, ay);
                                    if ui.selectable_label(on, if on { "●" } else { "○" }).clicked() {
                                        d.anchor = (ax, ay);
                                    }
                                }
                                ui.end_row();
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() {
                            apply = Some((d.resample, d.size, d.mode, d.anchor));
                        }
                    });
                });
            if !open {
                close = true;
            }
        }
        if let Some(d) = &self.canvas_dialog {
            self.canvas_last = (d.keep_ratio, d.mode, d.anchor);
        }
        if let Some((resample, [nw, nh], mode, anchor)) = apply {
            self.canvas_dialog = None;
            if (nw, nh) != (self.doc.width, self.doc.height) && self.shows(nw, nh) {
                // пересэмплирование идёт целым буфером старого и нового размера
                let fits = u64::from(nw) * u64::from(nh) <= paint_core::document::MAX_FLAT;
                if resample && (!fits || self.too_big_for_whole()) {
                    if !fits {
                        self.status = trf("Холст {0}×{1} слишком велик для этого действия: нужно больше 2 ГБ памяти разом", &[&nw, &nh]);
                    }
                } else if resample {
                    self.canvas_op(|d| d.resample_canvas(nw, nh, mode));
                } else {
                    self.canvas_op(|d| d.resize_canvas(nw, nh, anchor));
                }
            }
        } else if close {
            self.canvas_dialog = None;
        }
        self.open_picker_window(ctx);
        if self.show_open {
            let mut open = true;
            crate::sai_ui::dialog(tr("Открыть"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(tr("Путь к файлу .sai2 (или перетащите файл в окно):"));
                    ui.add(egui::TextEdit::singleline(&mut self.open_path).desired_width(420.0));
                    ui.horizontal(|ui| {
                        if ui.button(tr("Открыть")).clicked() && !self.open_path.trim().is_empty()
                        {
                            self.open(PathBuf::from(self.open_path.trim()));
                            self.show_open = false;
                        }
                    });
                });
            self.show_open &= open;
        }
        self.assets_window(ctx);
        self.library_window(ctx);
        if self.ask_gray {
            let mut choice = None;
            let mut open = true;
            crate::sai_ui::dialog(tr("Оттенки серого")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label(tr("Все слои холста станут серыми. Цвет вернёт только отмена (Ctrl+Z)."));
                ui.horizontal(|ui| {
                    if ui.button(tr("Перевести")).clicked() {
                        choice = Some(true);
                    }
                });
            });
            if !open {
                choice = Some(false);
            }
            if let Some(ok) = choice {
                self.ask_gray = false;
                if ok {
                    if self.transform.is_some() {
                        self.finish_transform(true);
                    }
                    let keys = self.doc.to_grayscale();
                    self.invalidate(keys);
                    self.thumbs.clear();
                    self.dirty = true;
                }
            }
        }
        self.new_canvas_window(ctx);
        if self.show_save_as {
            let mut open = true;
            crate::sai_ui::dialog(tr("Сохранить как")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label(tr("Путь к файлу проекта:"));
                ui.add(egui::TextEdit::singleline(&mut self.save_path).desired_width(460.0));
                if self.had_vectors {
                    ui.colored_label(egui::Color32::from_rgb(170, 60, 20), tr("В открытом файле есть слои контура или фигур: их кривые пока сохраняются\nрастром. Поэтому предложен новый файл — исходный останется нетронутым."));
                }
                let path = PathBuf::from(self.save_path.trim());
                let exists = path.exists();
                if exists {
                    ui.colored_label(egui::Color32::from_rgb(170, 60, 20), tr("Такой файл уже есть — он будет заменён."));
                }
                ui.horizontal(|ui| {
                    if ui.button(if exists { tr("Заменить") } else { tr("Сохранить") }).clicked() && !self.save_path.trim().is_empty() {
                        let ext = layered_ext(&path).unwrap_or_else(|| default_doc_ext(&self.doc));
                        self.save_to(path.with_extension(ext));
                        self.show_save_as = false;
                    }
                });
            });
            self.show_save_as &= open;
        }
        if self.show_about {
            let mut open = true;
            crate::sai_ui::dialog(tr("О программе")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label(trf("GrazySAI {0} — редактор по образцу PaintTool SAI 2, личный проект.", &[&env!("CARGO_PKG_VERSION")]));
                ui.horizontal(|ui| {
                    ui.label(tr("Исходный код:"));
                    if ui.link("github.com/R19988088/GrazySAI.C").clicked() {
                        update::open_url(update::REPO);
                    }
                });
                ui.label(tr("Открывает .sai2 (растровые слои, папки, контур, фигуры), рисует кистью образца."));
            });
            self.show_about &= open;
        }
        if self.show_update {
            self.update_window(ctx);
        }
        if self.exit_ask {
            self.exit_window(ctx);
        }
        if self.opts_edit.is_some() {
            self.options_window(ctx);
        }
        if self.show_history {
            self.history_window(ctx);
        }
        self.new_preset_window(ctx);
        self.rename_preset_window(ctx);
        self.brush_params_window(ctx);
        if self.popup_at.is_some() {
            self.popup_palette(ctx);
        }
        if !self.refs.is_empty() {
            self.reference_windows(ctx);
        }
        if self.plugin_ask.is_some() || self.plugin_install.is_some() || self.show_plugins {
            self.plugin_windows(ctx);
        }
        self.record_export_window(ctx);
        self.s3d_window(ctx);
        self.style_window(ctx);
        self.canvas_settings_window(ctx);
        self.actions_window(ctx);
        self.customize_windows(ctx);
        self.timeline_window(ctx);
        self.puppet_window(ctx);
        if self.puppet.drag.as_ref().is_some_and(|d| d.2.is_some()) {
            ctx.request_repaint();
        }
        if self.show_watermark {
            self.watermark_window(ctx);
        }
        if self.viewer.is_some() {
            self.viewer_window(ctx);
        }
    }

    /// Черновик: рисование текущей кистью, Alt + щелчок или правая кнопка — взять цвет.
    fn scratch_pad(&mut self, ui: &mut egui::Ui) {
        // масштаб экрана сменился (другой монитор, «Масштаб интерфейса») — черновик заново
        let ppp = ui.ctx().pixels_per_point();
        if (self.scratch.scale - ppp).abs() > 0.01 && self.scratch.live.is_none() {
            self.scratch = ScratchPad::new(ppp);
        }
        let k = self.scratch.scale;
        let size = Vec2::new(ScratchPad::W as f32, ScratchPad::H as f32);
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        // точка экрана → пиксель черновика
        let local = |p: Pos2| ((p - rect.min) * k).to_pos2();
        let alt = ui.input(|i| i.modifiers.alt);
        let pick = |pad: &ScratchPad, p: Pos2| -> Option<Color32> {
            let (w, h) = (pad.doc.width, pad.doc.height);
            let (x, y) = (p.x as i32, p.y as i32);
            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                return None;
            }
            let flat = pad.doc.flatten();
            let i = ((y as u32 * w + x as u32) * 4) as usize;
            Some(Color32::from_rgb(flat[i], flat[i + 1], flat[i + 2]))
        };
        if resp.secondary_clicked() || (alt && resp.clicked()) {
            if let Some(c) = resp.interact_pointer_pos().and_then(|p| pick(&self.scratch, local(p))) {
                self.set_color(c);
            }
        } else if !alt {
            // нажим пера — как на холсте
            let (pressure, _) = self.pressure();
            if resp.drag_started_by(egui::PointerButton::Primary) {
                let mut params = self.brushes[self.brush].params;
                params.size = params.size.min(60.0);
                if self.transparent {
                    params.erase = true;
                    params.mix = None;
                }
                let mut stroke = Stroke::new(params);
                let rgb = self.stroke_color(&mut stroke);
                let mut live = LiveStroke::new(vec![0], stroke, rgb);
                live.stroke.set_bounds(self.scratch.doc.width as i32, self.scratch.doc.height as i32);
                self.scratch.live = Some(live);
            }
            if self.scratch.live.is_some() {
                // все движения пера за кадр, а не одно последнее — иначе мазок становится ломаной
                let mut pts: Vec<Pos2> = ui.input(|i| i.events.iter().filter_map(|e| if let egui::Event::PointerMoved(p) = e { Some(*p) } else { None }).collect());
                if pts.is_empty() {
                    pts.extend(resp.interact_pointer_pos());
                }
                if let Some(live) = self.scratch.live.as_mut() {
                    for p in pts {
                        let q = local(p);
                        live.stroke.add_point(InputPoint { x: q.x, y: q.y, pressure });
                    }
                    self.scratch.doc.live_update(live);
                    if live.stroke.is_mixing() {
                        let _ = self.scratch.doc.flush_live_vram(live);
                    }
                    self.scratch.dirty = true;
                }
            }
            if resp.drag_stopped() {
                if let Some(live) = self.scratch.live.take() {
                    self.scratch.doc.live_finish(live);
                    self.scratch.dirty = true;
                }
            }
        }
        if self.scratch.dirty || self.scratch.tex.is_none() {
            let (w, h) = (self.scratch.doc.width as usize, self.scratch.doc.height as usize);
            let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &self.scratch.doc.flatten());
            self.scratch.tex = Some(ui.ctx().load_texture("scratch", img, egui::TextureOptions::NEAREST));
            self.scratch.dirty = false;
        }
        if let Some(t) = &self.scratch.tex {
            ui.painter().image(t.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }
        ui.painter().rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
        resp.on_hover_text(tr("Черновик: рисуйте текущей кистью; Alt + щелчок или правая кнопка — взять цвет"));
        // «×» в углу — очистить (рисуется сам: `ui.put` сдвинул бы следующие панели)
        let clear = Rect::from_min_size(rect.right_top() + Vec2::new(-16.0, 2.0), Vec2::splat(14.0));
        let cr = ui.interact(clear, ui.id().with("scratch_clear"), egui::Sense::click()).on_hover_text(tr("Очистить черновик"));
        ui.painter().rect_filled(clear, 2.0, if cr.hovered() { sai_ui::gray(225) } else { sai_ui::gray(245) });
        ui.painter().rect_stroke(clear, 2.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
        ui.painter().text(clear.center(), egui::Align2::CENTER_CENTER, "×", egui::FontId::proportional(12.0), sai_ui::ink());
        if cr.clicked() {
            self.scratch = ScratchPad::new(ppp);
        }
    }

    /// Только что было сочетание с Ctrl/Alt — Ctrl + перетаскивание слой пока не двигает.
    fn move_guarded(&self) -> bool {
        self.last_mod_key.is_some_and(|t| t.elapsed() < Duration::from_millis(self.opts.move_guard_ms as u64))
    }

    /// Окно «Настройки» (как Options в SAI 2017).
    fn add_reference(&mut self, path: &std::path::Path) {
        match paint_core::io::load_image(path) {
            Ok((w, h, rgba)) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.next_ref += 1;
                let scale = (360.0 / w.max(h).max(1) as f32).min(1.0);
                self.refs.push(RefImage { id: self.next_ref, name, size: [w as usize, h as usize], rgba, tex: None, opacity: 1.0, scale });
            }
            Err(e) => self.status = trf("Картинка не открылась: {0}", &[&e]),
        }
    }

    /// Окна опорных картинок. Непрозрачность действует на всё окно (холст виден сквозь него),
    /// размер картинки — свой масштаб окна (колесо над картинкой или ползунок), а не размер окна.
    fn reference_windows(&mut self, ctx: &egui::Context) {
        let mut close = Vec::new();
        let mut pick = None;
        let picker = self.tool == Tool::Picker;
        for r in self.refs.iter_mut() {
            let tex = r.tex.get_or_insert_with(|| ctx.load_texture(format!("ref{}", r.id), egui::ColorImage::from_rgba_unmultiplied(r.size, &r.rgba), egui::TextureOptions::LINEAR)).id();
            let mut open = true;
            crate::sai_ui::dialog(&r.name).id(egui::Id::new(("ref", r.id))).open(&mut open).resizable(false).opacity(r.opacity).show(ctx, |ui| {
                ui.spacing_mut().slider_width = 110.0;
                ui.add(egui::Slider::new(&mut r.opacity, 0.1..=1.0).show_value(false).text(tr("Непрозрачность")));
                ui.add(egui::Slider::new(&mut r.scale, 0.05..=4.0).logarithmic(true).show_value(false).text(tr("Масштаб")));
                let size = Vec2::new(r.size[0] as f32, r.size[1] as f32) * r.scale;
                let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                ui.painter().image(tex, rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::from_white_alpha((r.opacity * 255.0) as u8));
                if resp.hovered() {
                    let wheel = ui.input(|i| i.raw_scroll_delta.y);
                    if wheel != 0.0 {
                        r.scale = (r.scale * if wheel > 0.0 { 1.1 } else { 1.0 / 1.1 }).clamp(0.05, 4.0);
                    }
                }
                if resp.clicked() && (picker || ui.input(|i| i.modifiers.alt)) {
                    if let Some(pos) = resp.interact_pointer_pos() {
                        let x = (((pos.x - rect.left()) / r.scale) as usize).min(r.size[0] - 1);
                        let y = (((pos.y - rect.top()) / r.scale) as usize).min(r.size[1] - 1);
                        let i = (y * r.size[0] + x) * 4;
                        pick = Some(Color32::from_rgb(r.rgba[i], r.rgba[i + 1], r.rgba[i + 2]));
                    }
                }
                resp.on_hover_text(tr("Пипетка или Alt + щелчок — взять цвет, колесо — масштаб"));
            });
            if !open {
                close.push(r.id);
            }
        }
        self.refs.retain(|r| !close.contains(&r.id));
        if let Some(c) = pick {
            self.set_color(c);
        }
    }

    /// Палитра у курсора: недавние цвета, образцы, кисти сетки; выбор или щелчок мимо — закрыть.
    fn popup_palette(&mut self, ctx: &egui::Context) {
        let Some(at) = self.popup_at else { return };
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut pick: Option<Color32> = None;
        let mut tool: Option<usize> = None;
        let swatches: Vec<Color32> = self.swatches.iter().flatten().copied().take(32).collect();
        let names: Vec<String> = self.brushes.iter().map(|b| b.custom.clone().unwrap_or_else(|| tr(b.name).to_string())).collect();
        let area = egui::Area::new(egui::Id::new("popup_palette")).fixed_pos(at).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(16.0 * 12.0);
                let cell = 16.0;
                for row in [self.recent_colors.clone(), swatches] {
                    if row.is_empty() {
                        continue;
                    }
                    for chunk in row.chunks(12) {
                        if let Some(c) = sai_ui::recent_row(ui, chunk, cell) {
                            pick = Some(c);
                        }
                    }
                    ui.add_space(3.0);
                }
                ui.separator();
                egui::Grid::new("popup_tools").num_columns(3).spacing([2.0, 2.0]).show(ui, |ui| {
                    for (i, n) in names.iter().enumerate() {
                        if ui.selectable_label(i == self.brush && self.tool == Tool::Brush, n).clicked() {
                            tool = Some(i);
                        }
                        if i % 3 == 2 {
                            ui.end_row();
                        }
                    }
                });
            });
        });
        // щелчок мимо окошка закрывает его (кроме кадра, где оно открылось: нажатие и отпускание
        // правой кнопки могут прийти в одном кадре)
        if ctx.cumulative_pass_nr() != self.popup_frame && ctx.input(|i| i.pointer.any_pressed()) && !area.response.contains_pointer() {
            close = true;
        }
        if let Some(c) = pick {
            self.set_color(c);
            close = true;
        }
        if let Some(i) = tool {
            self.tool = Tool::Brush;
            self.brush = i;
            close = true;
        }
        if close {
            self.popup_at = None;
        }
    }

    /// Окно истории: шаги по порядку, щелчок — вернуться к состоянию после шага.
    fn history_window(&mut self, ctx: &egui::Context) {
        let (undo, redo) = self.doc.history_steps();
        let label = |i: &paint_core::StepInfo| {
            use paint_core::StepKind as K;
            let what = match i.kind {
                K::Paint => tr("Рисование"),
                K::NewLayer => tr("Новый слой"),
                K::DeleteLayer => tr("Удаление слоя"),
                K::Mask => tr("Маска слоя"),
                K::Vector => tr("Контур"),
                K::Scene3d => tr("Сцена 3D"),
                K::Selection => tr("Выделение"),
                K::Canvas => tr("Холст"),
                K::Other => tr("Изменение"),
            };
            match &i.layer {
                Some(l) => format!("{what} — {l}"),
                None => what.to_string(),
            }
        };
        let mut open = true;
        // сколько шагов отменить (+) или повторить (−)
        let mut go: Option<i64> = None;
        crate::sai_ui::dialog(tr("История")).id(egui::Id::new("history_window")).open(&mut open).default_width(240.0).default_height(360.0).resizable(true).show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                let n = undo.len() as i64;
                if ui.selectable_label(undo.is_empty(), tr("Исходное состояние")).clicked() {
                    go = Some(n);
                }
                for (i, step) in undo.iter().enumerate() {
                    if ui.selectable_label(i + 1 == undo.len(), format!("{}. {}", i + 1, label(step))).clicked() {
                        go = Some(n - 1 - i as i64);
                    }
                }
                for (j, step) in redo.iter().enumerate() {
                    let text = egui::RichText::new(format!("{}. {}", undo.len() + j + 1, label(step))).color(sai_ui::dim());
                    if ui.selectable_label(false, text).clicked() {
                        go = Some(-(j as i64 + 1));
                    }
                }
            });
        });
        if !open {
            self.show_history = false;
        }
        match go {
            Some(k) if k > 0 => (0..k).for_each(|_| self.undo()),
            Some(k) if k < 0 => (0..-k).for_each(|_| self.redo()),
            _ => {}
        }
    }

    fn options_window(&mut self, ctx: &egui::Context) {
        let Some(mut o) = self.opts_edit else { return };
        let (mut ok, mut cancel) = (false, false);
        let mut open = true;
        crate::sai_ui::dialog(tr("Настройки")).open(&mut open).collapsible(false).resizable(false).default_width(460.0).anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO).show(ctx, |ui| {
            let head = |ui: &mut egui::Ui, t: &str| {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(t).color(Color32::from_rgb(160, 70, 20)));
                ui.separator();
            };
            head(ui, tr("Общие"));
            ui.checkbox(&mut o.dbl_props, tr("Двойной щелчок по слою открывает свойства"));
            ui.checkbox(&mut o.swap_zoom, tr("Колесо мыши масштабирует наоборот"));
            ui.checkbox(&mut o.esc_nav, tr("Esc — навигация вида: масштаб и поворот")).on_hover_text(tr("Короткий Esc возвращает угол; удержание с мышью — только масштаб и поворот"));
            ui.checkbox(&mut o.size_relative, tr("Клавиши размера кисти меняют его на четверть, а не по списку"));
            head(ui, tr("Клавиши инструментов и функций"));
            ui.checkbox(&mut o.spring_tools, tr("Удержание клавиши инструмента — временный выбор до отпускания"));
            ui.checkbox(&mut o.spring_color, tr("То же для смены основного цвета (X)"));
            ui.checkbox(&mut o.spring_funcs, tr("То же для функций (*)"));
            ui.horizontal(|ui| {
                ui.label(tr("Удержание считается с, мс:"));
                ui.add(egui::DragValue::new(&mut o.spring_ms).range(50..=2000));
            });
            ui.checkbox(&mut o.popup_palette, tr("Правый щелчок по холсту открывает палитру: цвета и кисти"));
            // кнопки пера — у планшетов это средняя и правая кнопки мыши
            let names = [tr("ничего"), tr("рука"), tr("пипетка"), tr("палитра у курсора"), tr("отменить")];
            for (label, v, id) in [(tr("Нижняя кнопка пера (средняя кнопка мыши):"), &mut o.btn_middle, "btn_mid"), (tr("Верхняя кнопка пера (правая кнопка мыши):"), &mut o.btn_right, "btn_right")] {
                ui.horizontal(|ui| {
                    ui.label(label);
                    egui::ComboBox::from_id_salt(id).selected_text(names[(*v as usize).min(4)]).show_ui(ui, |ui| {
                        for (k, n) in names.iter().enumerate() {
                            ui.selectable_value(v, k as u8, *n);
                        }
                    });
                });
            }
            ui.checkbox(&mut o.psd16, tr("PSD и PSB — 16 бит на канал (точнее, файл больше)"));
            ui.checkbox(&mut o.psd_exact, tr("PSD и PSB: сохранить вид точно — слои с режимами SAI пишутся готовым видом"));
            ui.checkbox(&mut o.duplex_revert, tr("Повторное нажатие клавиши инструмента возвращает прежний"));
            ui.weak(tr("(*) Зеркало вида, «Не замечать линейку», «Прямая линия»"));
            head(ui, tr("Защита от случайного сдвига слоя"));
            ui.horizontal(|ui| {
                ui.label(tr("После сочетания с Ctrl или Alt Ctrl + перетаскивание не двигает слой, мс:"));
                ui.add(egui::DragValue::new(&mut o.move_guard_ms).range(0..=2000));
            });
            head(ui, tr("Память и восстановление"));
            ui.horizontal(|ui| {
                ui.label(tr("Память истории, МБ (верхний предел; при нехватке свободной RAM снижается):"));
                ui.add(egui::DragValue::new(&mut o.history_mb).range(64..=65536).speed(16));
            });
            ui.horizontal(|ui| {
                ui.label(tr("Копия для восстановления после сбоя — раз в, мин:"));
                ui.add(egui::DragValue::new(&mut o.recovery_min).range(1..=60));
            });
            head(ui, tr("Кривая нажима пера"));
            ui.horizontal(|ui| {
                sai_ui::curve_editor(ui, &mut o.pressure_curve, 140.0);
                ui.vertical(|ui| {
                    ui.weak(tr("По горизонтали — нажим пера, по вертикали — нажим для кисти. Тяните точки; выше прямой — мягче, ниже — жёстче."));
                    if ui.button(tr("Прямая")).clicked() {
                        o.pressure_curve = paint_core::curve::PressureCurve::default();
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label(tr("Минимальный нажим для мазка:"));
                let mut v = o.min_pressure * 100.0;
                if ui.add(egui::DragValue::new(&mut v).range(0.0..=90.0).suffix("%")).changed() {
                    o.min_pressure = (v / 100.0).clamp(0.0, 0.9);
                }
            }).response.on_hover_text(tr("Слабее — перо не рисует (защита от случайных касаний); нажим отсчитывается от этого порога"));
            ui.checkbox(&mut o.wintab, tr("Windows: перо через WinTab (нужен перезапуск)")).on_hover_text(tr("WinTab даёт нажим, наклон и поворот пера, если драйвер планшета его поддерживает; выключено или без WinTab — Windows Ink"));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ok = ui.button("OK").clicked();
                if ui.button(tr("По умолчанию")).clicked() {
                    o = Options::default();
                }
            });
        });
        if !open {
            cancel = true;
        }
        if ok {
            self.opts = o;
            paint_core::history_disk::set_ram_budget(o.history_mb as usize * (1 << 20));
            self.save_settings();
            self.opts_edit = None;
        } else if cancel {
            self.opts_edit = None;
        } else {
            self.opts_edit = Some(o);
        }
    }

    /// Есть ли несохранённое хоть в одном холсте.
    fn any_dirty(&self) -> bool {
        self.dirty || self.tabs.iter().flatten().any(|t| t.dirty)
    }

    /// Закрытие окна программы: при несохранённом — вопрос (как у SAI при выходе).
    fn check_exit(&mut self, ctx: &egui::Context) {
        // macOS: красная кнопка последнего окна с рисунком возвращает на стартовую
        // страницу, а не завершает программу. Выход из меню (Cmd+Q) помечен
        // `quit_requested` и проходит обычным путём.
        #[cfg(target_os = "macos")]
        if ctx.input(|i| i.viewport().close_requested())
            && !self.exit_ok
            && !self.quit_requested
            && !self.startup_new
            && self.close_ask.is_none()
        {
            let open_tabs = self.tabs.iter().filter(|t| t.is_some()).count();
            if open_tabs <= 1 {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.request_close_tab(self.active_tab);
                return;
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.exit_ok {
            if self.any_dirty() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.exit_ask = true;
            } else {
                self.exit_ok = true;
            }
        }
        if !self.exit_saving {
            return;
        }
        // «Сохранить»: холсты по очереди; окно имени ещё открыто — ждём
        if self.file_dialog.is_some() || self.show_save_as {
            return;
        }
        if let Some(c) = self.exit_waiting.take() {
            let still = if c == self.active_tab { self.dirty } else { self.tabs.get(c).and_then(|t| t.as_ref()).is_some_and(|t| t.dirty) };
            if still {
                // сохранение отменили — программа остаётся открытой
                self.exit_saving = false;
                self.quit_requested = false;
                self.status = String::from(tr("Выход отменён: холст не сохранён"));
                return;
            }
        }
        if self.dirty {
            self.exit_waiting = Some(self.active_tab);
            self.save();
            return;
        }
        if let Some(c) = (0..self.tabs.len()).find(|&c| self.tabs[c].as_ref().is_some_and(|t| t.dirty)) {
            if let Some(v) = self.views.iter().position(|v| v.canvas == c) {
                self.switch_view(v);
                return;
            }
        }
        self.exit_saving = false;
        self.exit_ok = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Окно «Сохранить изменения?» при выходе.
    fn exit_window(&mut self, ctx: &egui::Context) {
        let mut names = Vec::new();
        for (i, v) in self.views.iter().enumerate() {
            let (name, dirty) = match &self.tabs[v.canvas] {
                Some(t) => (t.title(), t.dirty),
                None => (self.file_name(), self.dirty),
            };
            if dirty && !names.contains(&name) && i < 1000 {
                names.push(name);
            }
        }
        let mut choice = None;
        let mut open = true;
        // Панель «Выход»: ширина по общей форме диалогов (419 физ. px + поля 20×15),
        // шрифты — штатные стили egui, как в прежнем окне (размер шрифта не меняем);
        // внизу отдельно показана кнопка «Отмена».
        crate::sai_ui::dialog(tr("Выход")).open(&mut open).collapsible(false).resizable(false).form().top_frame().anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO).show(ctx, |ui| {
            ui.label(tr("Сохранить изменения в рисунках?"));
            for n in &names {
                ui.label(format!("• {n}"));
            }
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                // Слева — «Отмена» и «Не сохранять», справа — крайняя правая «Сохранить».
                if ui.button(tr("Отмена")).clicked() {
                    choice = Some(2);
                }
                if ui.button(tr("Не сохранять")).clicked() {
                    choice = Some(1);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr("Сохранить")).clicked() {
                        choice = Some(0);
                    }
                });
            });
        });
        if !open {
            choice = Some(2);
        }
        match choice {
            Some(0) => {
                self.exit_ask = false;
                self.exit_saving = true;
            }
            Some(1) => {
                self.exit_ask = false;
                self.exit_ok = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Some(2) => {
                self.exit_ask = false;
                self.quit_requested = false;
            }
            _ => {}
        }
    }
}

/// Миниатюра слоя поверх белого: ближайшие точки на сетке `size`×`size` с полями по пропорции.
/// Щелчок `(x, y)` по надписи: номер ближайшего места курсора, если щелчок в рамке надписи.
fn text_hit(t: &paint_formats::sai2_text::TextLayer, x: f64, y: f64) -> Option<usize> {
    let carets = paint_formats::sai2_text::caret_positions(t);
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in carets.iter().flatten() {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    let pad = 4.0;
    if x < x0 - pad || x > x1 + pad || y < y0 - pad || y > y1 + pad {
        return None;
    }
    // ближайший курсор: по середине его отрезка
    (0..carets.len()).min_by(|&a, &b| {
        let d = |i: usize| {
            let c = carets[i];
            let (mx, my) = ((c[0][0] + c[1][0]) / 2.0, (c[0][1] + c[1][1]) / 2.0);
            (mx - x).powi(2) + (my - y).powi(2)
        };
        d(a).total_cmp(&d(b))
    })
}

fn layer_thumbnail(doc: &Document, path: &[usize], size: usize) -> Option<egui::ColorImage> {
    let layer = doc.layer(path)?;
    let (w, h) = (doc.width as f32, doc.height as f32);
    let k = (w / size as f32).max(h / size as f32);
    let (ox, oy) = ((size as f32 - w / k) / 2.0, (size as f32 - h / k) / 2.0);
    let mut img = egui::ColorImage::new([size, size], Color32::WHITE);
    for y in 0..size {
        for x in 0..size {
            let (cx, cy) = (((x as f32 + 0.5 - ox) * k) as i32, ((y as f32 + 0.5 - oy) * k) as i32);
            if cx < 0 || cy < 0 || cx >= doc.width as i32 || cy >= doc.height as i32 {
                img[(x, y)] = Color32::from_gray(225);
                continue;
            }
            let [r, g, b, a] = paint_core::pixel::to_rgba8(layer.pixels.get(cx, cy));
            let a = a as u32;
            let over = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
            img[(x, y)] = Color32::from_rgb(over(r), over(g), over(b));
        }
    }
    Some(img)
}

/// Миниатюра маски слоя: белое — слой виден, чёрное — скрыт.
fn layer_has_mask(doc: &Document, path: &[usize]) -> bool {
    doc.layer(path).is_some_and(|l| l.mask.is_some())
}

fn mask_thumbnail(doc: &Document, path: &[usize], size: usize) -> Option<egui::ColorImage> {
    let mask = doc.layer(path)?.mask.as_ref()?;
    let (w, h) = (doc.width as f32, doc.height as f32);
    let k = (w / size as f32).max(h / size as f32);
    let (ox, oy) = ((size as f32 - w / k) / 2.0, (size as f32 - h / k) / 2.0);
    let mut img = egui::ColorImage::new([size, size], Color32::from_gray(225));
    for y in 0..size {
        for x in 0..size {
            let (cx, cy) = (((x as f32 + 0.5 - ox) * k) as i32, ((y as f32 + 0.5 - oy) * k) as i32);
            if cx >= 0 && cy >= 0 && cx < doc.width as i32 && cy < doc.height as i32 {
                let m = mask.hide.get(cx, cy).min(0x4000) as u32;
                img[(x, y)] = Color32::from_gray((255 - m * 255 / 0x4000) as u8);
            }
        }
    }
    Some(img)
}

fn count_layers(layers: &[Layer]) -> usize {
    layers
        .iter()
        .map(|l| 1 + l.children.as_deref().map_or(0, count_layers))
        .sum()
}

/// Занято и всего на диске с папкой `dir`, байт (как «Drive Usage» в SAI — диск, куда уходит
/// история). `None` — узнать не удалось.
fn disk_use(dir: &std::path::Path) -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
        }
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: строка с нулём в конце, указатели — на свои переменные
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
        (ok != 0 && total > 0).then(|| (total - free, total))
    }
    #[cfg(xdg)]
    {
        use std::os::unix::ffi::OsStrExt;
        #[repr(C)]
        struct StatVfs {
            bsize: u64,
            frsize: u64,
            blocks: u64,
            bfree: u64,
            bavail: u64,
            files: u64,
            ffree: u64,
            favail: u64,
            fsid: u64,
            flag: u64,
            namemax: u64,
            spare: [i32; 6],
        }
        extern "C" {
            fn statvfs(path: *const std::ffi::c_char, buf: *mut StatVfs) -> i32;
        }
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        let mut st = std::mem::MaybeUninit::<StatVfs>::zeroed();
        // SAFETY: путь с нулём в конце, буфер — размера struct statvfs (glibc, 64 бита)
        let st = unsafe {
            if statvfs(c.as_ptr(), st.as_mut_ptr()) != 0 {
                return None;
            }
            st.assume_init()
        };
        let total = st.blocks * st.frsize;
        (total > 0).then(|| (total - st.bfree * st.frsize, total))
    }
    #[cfg(not(any(windows, xdg)))]
    {
        let _ = dir;
        None
    }
}

/// Занятая память процесса и вся память, байт (Linux; на других системах — нули).
fn memory_use() -> (u64, u64) {
    #[cfg(xdg)]
    {
        let rss = std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|s| {
                s.split_whitespace()
                    .nth(1)
                    .and_then(|v| v.parse::<u64>().ok())
            })
            .unwrap_or(0)
            * 4096;
        let total = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| {
                s.lines().find(|l| l.starts_with("MemTotal")).and_then(|l| {
                    l.split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse::<u64>().ok())
                })
            })
            .unwrap_or(0)
            * 1024;
        (rss, total)
    }
    #[cfg(not(xdg))]
    {
        (0, 0)
    }
}

fn first_raster(layers: &[Layer]) -> Option<Vec<usize>> {
    for (i, layer) in layers.iter().enumerate().rev() {
        match &layer.children {
            None => return Some(vec![i]),
            Some(children) => {
                if let Some(mut rest) = first_raster(children) {
                    rest.insert(0, i);
                    return Some(rest);
                }
            }
        }
    }
    None
}

/// Папка копий для восстановления (внутри папки настроек).
fn recovery_dir() -> Option<PathBuf> {
    settings::dir().map(|d| d.join("recovery"))
}

/// Ключ копии: путь сохранённого файла либо метка запуска и слой несохранённого холста.
/// Один документ — одна копия; разные работы не затирают друг друга.
fn recovery_key(file: Option<&std::path::Path>, doc: &Document, session: &str) -> String {
    if let Some(f) = file {
        // Пути Windows нечувствительны к регистру: один файл — одна копия.
        let path = f.to_string_lossy().to_lowercase();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in path.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("f{hash:016x}")
    } else {
        let layer = doc.layers.first().map_or(0, |l| l.uid);
        format!("{session}u{layer}")
    }
}

/// Прочитать все копии для восстановления: новые сверху; битые и заглушки 1×1 пропускаем.
fn recovery_entries() -> Vec<new_canvas::RecoveryEntry> {
    let Some(dir) = settings::dir() else { return Vec::new() };
    let mut out = Vec::new();
    // Копия прежних версий лежала прямо в папке настроек.
    let legacy = dir.join("recovery.sai2");
    if legacy.is_file() {
        if let Some(e) = recovery_entry(&legacy, &dir.join("recovery.txt")) {
            out.push(e);
        }
    }
    if let Ok(list) = std::fs::read_dir(dir.join("recovery")) {
        for item in list.flatten() {
            let path = item.path();
            if path.extension().and_then(|e| e.to_str()) != Some("sai2") {
                continue;
            }
            if let Some(e) = recovery_entry(&path, &path.with_extension("txt")) {
                out.push(e);
            }
        }
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out
}

fn recovery_entry(file: &std::path::Path, info: &std::path::Path) -> Option<new_canvas::RecoveryEntry> {
    let size = paint_formats::sai2::read_info(file).ok()?;
    if size.width.max(size.height) <= 1 {
        return None;
    }
    let text = std::fs::read_to_string(info).unwrap_or_default();
    let mut lines = text.lines();
    let original = lines.next().unwrap_or("").trim().to_string();
    let mut session = String::new();
    for line in lines {
        if let Some(v) = line.strip_prefix("session=") {
            session = v.trim().to_string();
        }
    }
    let modified = std::fs::metadata(file).ok().and_then(|m| m.modified().ok());
    Some(new_canvas::RecoveryEntry { file: file.to_path_buf(), original, size: [size.width, size.height], modified, session })
}

fn remove_recovery_entry(entry: &new_canvas::RecoveryEntry) {
    let _ = std::fs::remove_file(&entry.file);
    let _ = std::fs::remove_file(entry.file.with_extension("txt"));
}

#[cfg(target_os = "macos")]
impl PaintApp {
    fn run_mac_menu(&mut self, ctx: &egui::Context, cmd: mac_menu::Cmd) {
        use mac_menu::Cmd as M;
        match cmd {
            M::Action(a) => self.custom.forced = Some(a),
            M::About => self.show_about = true,
            M::Settings => self.opts_edit = Some(self.opts),
            M::Keys => self.show_keys = true,
            M::Hotkeys => self.show_keys = true,
            M::NewCanvas => {
                // как в меню окна: текстура нового холста — с текущего холста
                self.new_paper = self
                    .doc
                    .layers
                    .first()
                    .and_then(|l| l.paper.as_ref())
                    .map_or_else(String::new, |p| p.name.clone());
                self.show_new = true;
            }
            M::Recent(path) => {
                let p = std::path::PathBuf::from(path);
                if p.exists() {
                    self.open(p);
                } else {
                    self.status = trf("Файла больше нет: {0}", &[&p.display()]);
                    self.recent.retain(|r| *r != p);
                }
            }
            M::ClearRecent => {
                self.recent.clear();
                self.save_settings();
            }
            M::RecStart => self.start_recording(),
            M::RecStop => self.stop_recording_by(true),
            M::RecExport => {
                if let Some(f) = self.record_file() {
                    self.open_record_export(f);
                }
            }
            M::Actions => self.show_actions = true,
            M::Assets => self.assets = Some(AssetsWindow::default()),
            M::QuickAccess => {
                self.custom.show_quick = !self.custom.show_quick;
                self.save_settings();
            }
            M::WorkspaceApply(i) => self.apply_workspace(i),
            M::WorkspaceSave => {
                self.custom.ws_name = Some(trf("Пространство {0}", &[&(self.custom.workspaces.len() + 1)]));
            }
            M::WorkspaceDelete(i) => self.delete_workspace(i),
            M::PluginCommand(pi, ci) => {
                if let Some(c) = self.plugins.get(pi).and_then(|p| p.plugin.commands.get(ci)) {
                    let values: Vec<(String, f64)> = c.params.iter().map(|p| (p.id.clone(), p.default)).collect();
                    if c.params.is_empty() {
                        self.run_plugin(pi, ci, &values);
                    } else {
                        self.plugin_ask = Some((pi, ci, values));
                    }
                }
            }
            M::RefImage => {
                let dir = self.file.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("x"));
                if !self.native_dialog(files::Ask::Reference, &dir) {
                    self.status = String::from(tr("Перетащите картинку в окно с Ctrl"));
                }
            }
            M::PixelGrid => self.pixel_grid = !self.pixel_grid,
            M::WrapAround => self.wrap_around = !self.wrap_around,
            M::FloatView => {
                self.float_view = Some(FloatView { zoom: self.zoom, offset: self.offset, angle: self.view_angle, flip: self.view_flip });
            }
            M::SwitchTab(i) => self.switch_tab(i),
            M::HsvMode(m) => self.win.hsv_mode = m,
            M::SwatchSize(m) => self.win.swatch_size = m,
            M::ToolsRight => {
                self.win.tools_right = !self.win.tools_right;
                // у стыкуемых панелей сторона — в дереве вкладок: собрать его заново
                if self.win.dock {
                    self.dock = dock::default_layout(self.win.tools_right, self.win.layers_right);
                }
            }
            M::LayersRight => {
                self.win.layers_right = !self.win.layers_right;
                if self.win.dock {
                    self.dock = dock::default_layout(self.win.tools_right, self.win.layers_right);
                }
            }
            M::Dock => self.win.dock = !self.win.dock,
            M::ResetDock => self.dock = dock::default_layout(self.win.tools_right, self.win.layers_right),
            M::DotCursor => {
                self.win.dot_cursor = !self.win.dot_cursor;
                self.save_settings();
            }
            M::BrushCircle => {
                self.win.brush_circle = !self.win.brush_circle;
                self.save_settings();
            }
            M::SizeNumbers => {
                self.win.size_numbers = !self.win.size_numbers;
                self.save_settings();
            }
            M::SizeListBottom => {
                self.win.size_list_bottom = !self.win.size_list_bottom;
                self.save_settings();
            }
            M::CheckUpdates => {
                self.check_updates = !self.check_updates;
                let mut s = settings::Settings::load();
                s.set("check_updates", self.check_updates as u8);
                s.save();
            }
            M::Github => update::open_url(update::REPO),
            M::Update => {
                update::check(&self.update, ctx);
                self.show_update = true;
            }
            M::Quit => {
                self.quit_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            M::Plugins => self.show_plugins = true,
            M::PluginsFolder => {
                if let Some(d) = plugins::dir() {
                    let _ = std::fs::create_dir_all(&d);
                    update::open_url(&d.display().to_string());
                }
            }
            M::Filter(k) => self.open_filter(k),
            M::FlipView => self.view_flip = !self.view_flip,
            M::Fit => self.fit_pending = true,
            M::ZoomIn => self.set_zoom(self.zoom * 1.25),
            M::ZoomOut => self.set_zoom(self.zoom / 1.25),
            M::ZoomFit => self.toggle_zoom_fit(),
            M::ZoomPick(i) => {
                if let Some(&z) = crate::ZOOMS.get(i as usize) {
                    self.set_zoom(z / 100.0 / self.ppp);
                }
            }
            M::CanvasResize(resample) => self.open_canvas_dialog(resample),
            M::CanvasGray => self.ask_gray = true,
            M::CanvasFlip(op) => {
                self.rec(actions::Step::Canvas(op));
                self.canvas_op(|d| match op {
                    0 => d.flip_canvas(true),
                    1 => d.flip_canvas(false),
                    2 => d.rotate_canvas(false),
                    _ => d.rotate_canvas(true),
                });
            }
            M::CanvasTrim => {
                self.rec(actions::Step::Trim);
                self.canvas_op(|d| d.trim_to_selection());
                self.sel_dirty = true;
            }
            M::CanvasBgColor => self.bg_color_edit = Some(self.doc.bg_color),
            M::AnimFolder => self.new_anim_folder(),
            M::AnimCel => self.new_cel(),
            M::AnimTimeline => {
                self.doc.timeline.enabled = !self.doc.timeline.enabled;
                self.clear_full_tiles();
                self.refresh_all();
                self.dirty = true;
            }
            M::AnimWindow => self.timeline.show = !self.timeline.show,
            M::AnimOnion => {
                self.doc.timeline.onion_on = !self.doc.timeline.onion_on;
                self.clear_full_tiles();
                self.refresh_all();
            }
            M::AnimOnionSettings => self.timeline.onion_settings = true,
            M::Lang(code) => self.set_language(code, ctx),
            M::Dark => {
                let on = !self.dark_theme;
                self.set_dark_theme(on, ctx);
            }
            M::Scale(n) => self.set_ui_scale([1.0, 1.25, 1.5, 2.0][n as usize % 4]),
            M::TogglePanel(i) => {
                let on = self.win.show.get(i).is_some_and(|v| !*v);
                self.set_panel_show(i, on);
            }
            M::SeparatePanel(i) => {
                let on = self.win.separate.get(i).is_some_and(|v| !*v);
                self.set_panel_separate(i, on);
            }
            M::History => self.show_history = !self.show_history,
            M::Presets => {
                self.presets_ui.open = !self.presets_ui.open;
                if self.presets_ui.open {
                    self.presets.reload();
                }
            }
            M::Hints => {
                let on = !keys::hints();
                self.set_key_hints(on);
            }
            M::Library => self.lib_win.open = true,
            M::SaveNumbered => self.save_numbered(),
            M::SaveBrushes => self.ask_save_brush(None),
            M::Watermark => {
                self.watermark_preview = None;
                self.show_watermark = true;
            }
            M::Export(ext) => self.export_as(ext),
            M::ViewerOpen => self.open_viewer(file_viewer::Mode::Open),
            M::ViewerSave => self.open_viewer(file_viewer::Mode::Save),
            M::ToggleViewer => {
                self.always_viewer = !self.always_viewer;
                self.save_settings();
            }
            M::CopyBounds => self.copy(false, true),
            M::CanvasBgMode(n) => {
                let code = [0x40u8, 0x30, 0x20, 0x10, 0x00, 0x21, 0x11, 0x01][(n as usize).min(7)];
                let color = self.doc.bg_color;
                self.doc.set_background(code, color);
                self.invalidate_all();
                self.dirty = true;
            }
            M::CanvasFxColor(n) => {
                let fx = [4u8, 3, 2, 1, 0][(n as usize).min(4)];
                self.doc.effect_color = paint_core::paper::fx_tag(fx);
                self.invalidate_all();
                self.dirty = true;
            }
            M::LayerNew(n) => match n {
                1 => self.add_linework_layer(),
                2 => self.add_shape_layer(),
                3 => self.add_layer(true),
                _ => self.add_layer(false),
            },
            M::Layer3D => {
                let dir = self.file.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("x"));
                if !self.native_dialog(files::Ask::Model3d(false), &dir) {
                    self.status = String::from(tr("Окно выбора файла недоступно; перетащите файл модели в окно"));
                }
            }
            M::Layer3DWindow => {
                if self.s3d.is_some() {
                    self.show_3d = true;
                }
            }
            M::LayerAdjust(i) => {
                if let Some(a) = layer_style::kinds().get(i as usize) {
                    self.add_adjust_layer(a.clone());
                }
            }
            M::LayerPuppet => self.puppet.show = true,
            M::LayerStyle => self.show_style = true,
            M::LayerAction(n) => {
                use LayerAction as L;
                if let Some(a) = [
                    L::Duplicate,
                    L::Delete,
                    L::Clear,
                    L::Transfer,
                    L::Merge,
                    L::Up,
                    L::Down,
                ]
                .get(n as usize)
                {
                    self.layer_action(*a);
                }
            }
            M::LayerTurn(n) => match n {
                0 => self.layer_turn(Some(false), None),
                1 => self.layer_turn(Some(true), None),
                2 => self.layer_turn(None, Some(true)),
                _ => self.layer_turn(None, Some(false)),
            },
            M::LayerMask(n) => self.mask_command(n),
            M::LayerColorize => self.colorize_by_lines(),
            M::LayerRasterize => {
                self.s3d_finish();
                let path = self.selected.clone();
                let keys = self.doc.rasterize_layer(&path);
                self.invalidate(keys);
                self.thumbs.clear();
                self.dirty = true;
            }
            M::LayerLuminance => {
                let keys = self.doc.luminance_to_alpha(&self.selected.clone());
                self.invalidate(keys);
                self.thumbs.clear();
            }
        }
    }
}

/// Снимок того, что сейчас показано на холсте, — с учётом предпросмотра влажного края
/// (`render_tile`, а не слой как есть). Для проверок: `PAINT_VIRTUAL_PEN_MIDSHOT`.
fn save_shown_png(doc: &Document, path: &str) {
    let (w, h) = (doc.width as i32, doc.height as i32);
    let mut img = vec![0u8; (w * h * 4) as usize];
    let cols = (w + TILE - 1) / TILE;
    let rows = (h + TILE - 1) / TILE;
    for ty in 0..rows {
        for tx in 0..cols {
            let tile = doc.render_tile((tx, ty));
            for y in 0..TILE {
                let cy = ty * TILE + y;
                if cy >= h {
                    break;
                }
                for x in 0..TILE {
                    let cx = tx * TILE + x;
                    if cx >= w {
                        break;
                    }
                    let si = ((y * TILE + x) * 4) as usize;
                    let di = ((cy * w + cx) * 4) as usize;
                    img[di..di + 4].copy_from_slice(&tile[si..si + 4]);
                }
            }
        }
    }
    let r = paint_core::io::save_png(std::path::Path::new(path), doc.width, doc.height, &img);
    eprintln!("midshot: {} -> {path}", if r.is_ok() { "saved" } else { "failed" });
}

/// Свежее положение системного курсора в точках окна (начало — левый верхний угол
/// содержимого). Нужно для перетаскивания за заголовок: события указателя приходят пачками
/// (Windows склеивает `WM_MOUSEMOVE`), а системный курсор всегда актуален.
fn fresh_cursor_in_window(ctx: &egui::Context, hwnd: isize, ppp: f32) -> Option<egui::Pos2> {
    #[cfg(windows)]
    {
        let _ = ctx;
        crate::mouse_track::cursor_in_client(hwnd, ppp).map(|(x, y)| egui::pos2(x, y))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (hwnd, ppp);
        let origin = ctx.input(|i| i.viewport().inner_rect)?.min;
        let (x, y) = macos_cursor_screen_points()?;
        Some(egui::pos2(x, y) - origin.to_vec2())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (ctx, hwnd, ppp);
        None
    }
}

/// Положение курсора в экранных точках; начало координат — левый верхний угол главного
/// экрана, как у `viewport().inner_rect` в egui.
#[cfg(target_os = "macos")]
fn macos_cursor_screen_points() -> Option<(f32, f32)> {
    use std::ffi::c_void;

    #[repr(C)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
        fn CFRelease(cf: *const c_void);
    }

    // SAFETY: `CGEventCreate(NULL)` возвращает копию текущего события указателя (+1);
    // читаем её положение и сразу освобождаем.
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        if event.is_null() {
            return None;
        }
        let point = CGEventGetLocation(event);
        CFRelease(event as *const c_void);
        Some((point.x as f32, point.y as f32))
    }
}

/// Крупная кнопка большой панели закрытия (200×41): серая плашка с тёмной обводкой
/// и белой полужирной надписью; при наведении светлеет, при нажатии темнеет.
/// `s` — перевод физических пикселей макета в логические точки egui.
fn close_panel_button(ui: &mut egui::Ui, rect: egui::Rect, label: &str, s: f32) -> bool {
    let resp = ui.interact(rect, ui.id().with(("close_panel_btn", label)), egui::Sense::click());
    let (fill, edge) = if resp.is_pointer_button_down_on() {
        (sai_ui::gray(134), sai_ui::gray(100))
    } else if resp.hovered() {
        (sai_ui::gray(164), sai_ui::gray(112))
    } else {
        (sai_ui::gray(150), sai_ui::gray(112))
    };
    let p = ui.painter().clone();
    p.rect_filled(rect, 0.0, fill);
    p.rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32 * s, edge));
    let galley = p.layout_no_wrap(label.to_string(), egui::FontId::proportional(24.5 * s), egui::Color32::WHITE);
    let pos = Pos2::new(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5);
    p.galley(pos, galley.clone(), egui::Color32::WHITE);
    p.galley(pos + Vec2::new(0.55 * s, 0.0), galley, egui::Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Высота полосы заголовка окна: тёмная рамка плюс полоса заголовка диалога.
fn window_title_height(ctx: &egui::Context) -> f32 {
    let ppp = ctx.pixels_per_point();
    crate::sai_ui::dialog_frame(ppp) + crate::sai_ui::dialog_title_h(ppp)
}

/// Перетаскивание окна за полосу заголовка: положение считается от системного курсора
/// каждый кадр, а не из `pointer.delta`. Склеенные события приходят рывками, из-за чего
/// окно несколько десятых секунды стоит на месте, а потом прыгает.
fn drag_window_by_title(
    ctx: &egui::Context,
    area: egui::Id,
    pos_id: egui::Id,
    grab_id: egui::Id,
    pos: &mut egui::Pos2,
    title_h: f32,
    hwnd: isize,
    ppp: f32,
) -> bool {
    let (pressed, down) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
    if pressed {
        let hit = ctx
            .memory(|m| m.area_rect(area))
            .zip(ctx.input(|i| i.pointer.interact_pos()));
        if let Some((rect, p)) = hit {
            let bar = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), title_h));
            // окно должно быть верхним в этой точке, иначе тянем не то окно
            let on_top = ctx.layer_id_at(p).is_some_and(|l| l.id == area);
            // слева в заголовке — треугольник сворачивания, его не перехватываем
            if on_top && bar.contains(p) {
                ctx.data_mut(|d| d.insert_temp(grab_id, p - *pos));
            }
        }
    }
    let grab = ctx.data(|d| d.get_temp::<egui::Vec2>(grab_id));
    match (grab, down) {
        (Some(grab), true) => {
            let fresh = fresh_cursor_in_window(ctx, hwnd, ppp)
                .or_else(|| ctx.input(|i| i.pointer.latest_pos()));
            if let Some(p) = fresh {
                let screen = ctx.screen_rect();
                let w = ctx.memory(|m| m.area_rect(area)).map_or(240.0, |r| r.width());
                *pos = egui::pos2(
                    (p.x - grab.x).clamp(screen.left() - w + 48.0, screen.right() - 48.0),
                    (p.y - grab.y).clamp(screen.top(), screen.bottom() - 28.0),
                );
            }
            true
        }
        (Some(_), false) => {
            ctx.data_mut(|d| d.remove::<egui::Vec2>(grab_id));
            true
        }
        _ => false,
    }
}

impl eframe::App for PaintApp {
    /// Положение окон и плавающих панелей — в `window.ron` рядом с настройками; без настроек
    /// (прогоны проверок) ничего не запоминается.
    fn persist_egui_memory(&self) -> bool {
        settings::dir().is_some()
    }

    /// Для проверок: `PAINT_EXPORT_ON_EXIT=файл.png` — сохранить холст и вывести сводку по перу.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // штатный выход: метка «wgpu проверяется» больше не нужна
        if let Some(d) = settings::dir() {
            let _ = std::fs::remove_file(d.join("wgpu-starting"));
        }
        self.save_settings();
        self.stop_recording();
        for t in self.tabs.iter_mut().flatten() {
            if let Some(r) = t.rec.take() {
                let _ = r.stop(&mut t.doc, false);
            }
        }
        paint_core::history_disk::cleanup();
        // для проверок: PAINT_SAVE_ON_EXIT=файл.sai2 — сохранить документ при выходе
        if let Ok(out) = std::env::var("PAINT_SAVE_ON_EXIT") {
            let r = paint_formats::sai2_write::save(&self.doc, std::path::Path::new(&out));
            eprintln!("save: {} -> {out}", if r.is_ok() { "saved" } else { "failed" });
        }
        // Копии, оставшиеся на диске, не трогаем: если работу закрыли с «не сохранять»,
        // её всё ещё можно восстановить на стартовой странице. Сохранённые работы
        // удаляют свою копию сразу в save_to.
        if let Some(job) = self.recovery_job.take() {
            let _ = job.join();
        }
        if let Ok(out) = std::env::var("PAINT_EXPORT_ON_EXIT") {
            let r = paint_core::io::save_png(std::path::Path::new(&out), self.doc.width, self.doc.height, &self.doc.flatten());
            eprintln!("export: {} -> {out}", if r.is_ok() { "saved" } else { "failed" });
            let info = self.pen.lock().map(|s| format!("{} [{}]", s.info, s.device)).unwrap_or_default();
            eprintln!("pen: {info}");
            for (src, (lo, hi, n)) in &self.pen_stats {
                eprintln!("pressure {src}: {n} замеров, от {lo:.3} до {hi:.3}");
            }
        }
    }

    /// Виртуальное перо: события касания с силой нажима и указателя, как от Windows Ink.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {        // Tab и Shift+Tab — панели и полный экран (как в SAI): забрать до egui, иначе он
        // переводит ими фокус по кнопкам
        if !ctx.wants_keyboard_input() {
            raw.events.retain(|e| match e {
                egui::Event::Key { key: egui::Key::Tab, pressed, modifiers, .. } if !modifiers.command => {
                    if *pressed {
                        self.tab_pressed = Some(modifiers.shift);
                    }
                    false
                }
                _ => true,
            });
        }
        // Большая панель «Сохранить перед закрытием?»: Y / N / C (и Esc — отмена) снимаем
        // до обработки сочетаний, иначе N и C успели бы переключить инструмент под панелью.
        if self.close_ask.is_some() {
            let mut key = None;
            raw.events.retain(|e| match e {
                egui::Event::Key { key: k, pressed: true, modifiers, .. } if !modifiers.command && !modifiers.alt && !modifiers.shift => match k {
                    egui::Key::Y => {
                        key = Some(CloseAnswer::Save);
                        false
                    }
                    egui::Key::N => {
                        key = Some(CloseAnswer::Discard);
                        false
                    }
                    egui::Key::C | egui::Key::Escape => {
                        key = Some(CloseAnswer::Cancel);
                        false
                    }
                    _ => true,
                },
                _ => true,
            });
            if key.is_some() {
                self.close_key = key;
            }
        }
        let Some(vp) = self.virtual_pen.as_mut() else { return };
        ctx.request_repaint();
        if !self.view.is_positive() {
            return;
        }
        let samples = vp.due();
        self.virtual_moves += samples.len() as u32;
        let finished = vp.finished();
        for smp in samples {
            let pos = ViewXf::new(self.view, self.zoom, self.offset, self.view_angle, self.view_flip).to_screen(Vec2::new(smp.x, smp.y));
            if let Ok(mut st) = self.pen.lock() {
                // обратный конец пера сообщает источник пера, как драйвер на Linux
                if smp.eraser {
                    st.eraser = true;
                    st.pressure = smp.pressure;
                    st.at = Some(Instant::now());
                } else {
                    st.eraser = false;
                    st.at = None;
                }
            }
            let (phase, button) = match smp.phase {
                virtual_pen::Phase::Down => (egui::TouchPhase::Start, Some(true)),
                virtual_pen::Phase::Move => (egui::TouchPhase::Move, None),
                virtual_pen::Phase::Up => (egui::TouchPhase::End, Some(false)),
            };
            raw.events.push(egui::Event::PointerMoved(pos));
            raw.events.push(egui::Event::Touch { device_id: egui::TouchDeviceId(7), id: egui::TouchId(0), phase, pos, force: Some(smp.pressure) });
            if let Some(pressed) = button {
                raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            }
        }
        if !self.virtual_mid {
            if let Ok(path) = std::env::var("PAINT_VIRTUAL_PEN_MIDSHOT") {
                let at = std::env::var("PAINT_VIRTUAL_PEN_MIDAT").ok().and_then(|v| v.parse().ok()).unwrap_or(55u32);
                if self.virtual_moves >= at && self.live.is_some() {
                    self.virtual_mid = true;
                    save_shown_png(&self.doc, &path);
                }
            }
        }
        if finished {
            self.virtual_done += 1;
            if self.virtual_done == 20 {
                // проверочный сценарий мог не получить отпускание пера отдельным кадром —
                // доводим штрих до конца, чтобы сохранить именно финальное сведение
                if self.live.is_some() {
                    self.end_stroke();
                }
                self.status = String::from(tr("Виртуальное перо: сценарий закончен"));
                if let Ok(out) = std::env::var("PAINT_VIRTUAL_PEN_OUT") {
                    let r = paint_core::io::save_png(std::path::Path::new(&out), self.doc.width, self.doc.height, &self.doc.flatten());
                    eprintln!("virtual pen: {} -> {out}", if r.is_ok() { "saved" } else { "save failed" });
                    if paint_core::prof::on() {
                        let ms = paint_core::prof::ms();
                        let calls = paint_core::prof::calls().max(1) as f64;
                        eprintln!("prof: calls={} total={:.1} ms ({:.2}/call)", paint_core::prof::calls(), ms[0], ms[0] / calls);
                        for i in 1..paint_core::prof::N {
                            eprintln!("prof: {} {:.1} ms ({:.2}/call)", paint_core::prof::NAMES[i], ms[i], ms[i] / calls);
                        }
                    }
                    self.exit_ok = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // Ctrl+Plus/Minus/0 в egui по умолчанию масштабируют весь интерфейс. В редакторе
        // эти же клавиши — команды масштаба холста, поэтому глобальный зум выключаем:
        // иначе окно прыгает целиком, а холст меняется только на один кадр.
        if ctx.options(|o| o.zoom_with_keyboard) {
            ctx.options_mut(|o| o.zoom_with_keyboard = false);
        }
        if let Some(rs) = frame.wgpu_render_state() {
            gpu_filter::set_current(&rs.device, &rs.queue);
            gpu_wet::set_current(&rs.device, &rs.queue);
            gpu_tip::set_current(&rs.device, &rs.queue);
            paint_gpu_lineart::set_current(&rs.device, &rs.queue);
            gpu_fill::set_current(&rs.device, &rs.queue);
            gpu_live::set_current(&rs.device, &rs.queue, rs.renderer.clone());
        } else if gpu_filter::current().is_none() || gpu_wet::current().is_none() || paint_gpu_lineart::current().is_none() || gpu_fill::current().is_none() {
            // окно рисуется через glow: вычисления всё равно должны получить wgpu-устройство
            if let Some((device, queue)) = gpu_device::device() {
                gpu_filter::set_current(&device, &queue);
                gpu_wet::set_current(&device, &queue);
                gpu_tip::set_current(&device, &queue);
                paint_gpu_lineart::set_current(&device, &queue);
                gpu_fill::set_current(&device, &queue);
            }
        }
        if !self.wet_checked {
            self.wet_checked = true;
            if let Ok(path) = std::env::var("PAINT_WET_CHECK") {
                self.wet_check(&path);
            }
        }
        self.liquify_tick(ctx);
        self.willow_tick();
        if !self.test_tool_done {
            self.test_tool_done = true;
            if let Ok(name) = std::env::var("PAINT_TEST_KIND") {
                if let Some(kind) = ToolKind::from_key(&name) {
                    let index = self.brushes.iter().position(|b| b.kind == kind).unwrap_or_else(|| {
                        self.brushes.push(kind.new_tool());
                        self.brushes.len() - 1
                    });
                    self.brush = index;
                    self.tool = Tool::Brush;
                    if let Ok(t) = std::env::var("PAINT_TEST_TARGET") {
                        self.liquify_target = t.parse().unwrap_or(0);
                    }
                } else {
                    // инструменты панели (не из сетки кистей) — для проверок протяжки допуска
                    self.tool = match name.as_str() {
                        "wand" => Tool::Wand,
                        "fill" => Tool::Fill,
                        "picker" => Tool::Picker,
                        _ => self.tool,
                    };
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            mac_menu::sync(self);
            if !self.mac_menu_ready {
                self.mac_menu_ready = true;
                mac_menu::install(ctx);
                mac_gesture::install();
            }
            mac_menu::ensure_titlebar();
            if let Some(cmd) = mac_menu::take() {
                self.run_mac_menu(ctx, cmd);
            }
        }
        // первые кадры нарисованы — запуск через wgpu удался (метка из main)
        {
            static FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 10 {
                if let Some(d) = settings::dir() {
                    let _ = std::fs::remove_file(d.join("wgpu-starting"));
                }
            }
        }
        menu_icons::set_font(ctx);
        // тема сменилась мимо флажка (рабочее пространство) — переоформить
        if ctx.style().visuals.dark_mode != sai_ui::is_dark() {
            sai_ui::apply_style(ctx);
        }
        self.ppp = ctx.pixels_per_point();
        // Кружок конца кадра собирается заново: если указатель ушёл с холста, старого не будет.
        self.cursor_end = None;
        // Положение пера в прошлом кадре — опора для проверки «источник пера молчит».
        self.pen_base = self.pen_cand.take();
        let _frame_timer = self.frame_stats.clone().filter(|_| self.live.is_some()).map(|s| {
            let now = Instant::now();
            FrameTimer(s, now, frame_gap_mark(now))
        });
        self.ctx = Some(ctx.clone());
        self.poll_file_dialog();
        self.check_exit(ctx);
        self.autosave();
        self.check_studio(ctx);
        self.recording_tick(ctx);
        self.s3d_sync();
        self.s3d_tick(ctx);
        if let Some(e) = self.dyn_error.as_ref().and_then(|e| e.borrow_mut().take()) {
            self.status = trf("Ошибка плагина «{0}»: {1}", &[&tr("Динамика"), &e.lines().next().unwrap_or("")]);
            self.plugin_log.push(e);
        }
        let all: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        // файлы пресетов холста — в свою папку `presets/canvas`
        let (canvas_preset_files, all): (Vec<PathBuf>, Vec<PathBuf>) = all.into_iter().partition(|p| {
            p.is_file()
                && (p.extension().is_some_and(|e| e.eq_ignore_ascii_case(canvas_presets::EXT))
                    || canvas_presets::Store::is_preset_archive(p))
        });
        for p in canvas_preset_files {
            self.import_canvas_preset_file(&p);
        }
        // файлы пресетов — в свою папку, отдельно от кистей и картинок
        let (preset_files, all): (Vec<PathBuf>, Vec<PathBuf>) = all.into_iter().partition(|p| {
            p.is_file()
                && (p.extension().is_some_and(|e| e.eq_ignore_ascii_case(presets::EXT)) || presets::Store::is_preset_archive(p))
        });
        for p in preset_files {
            self.import_preset_file(&p);
        }
        // кисти и папки с кистями — пачкой в библиотеку; остальное — первый файл, как раньше
        let (brushes, other): (Vec<PathBuf>, Vec<PathBuf>) = all.into_iter().partition(|p| p.is_dir() || library::is_brush_file(p));
        let shift_drop = ctx.input(|i| i.modifiers.shift);
        if !brushes.is_empty() && self.lib.is_some() && !(shift_drop && brushes.iter().all(|p| p.is_file())) {
            self.import_batch(brushes);
        } else if let Some(p) = brushes.into_iter().next() {
            self.add_tip(&p);
        }
        let dropped = other.into_iter().next();
        if let Some(path) = dropped {
            // с Ctrl картинка становится опорной, а не открывается
            if ctx.input(|i| i.modifiers.command) {
                self.add_reference(&path);
            } else if ctx.input(|i| i.modifiers.shift) {
                // с Shift — отпечаток текущей кисти
                self.add_tip(&path);
            } else {
                self.open_path = path.display().to_string();
                self.open(path);
            }
        }
        'shortcuts: {
        // клавиша для инструмента сетки (окно «Свойства»)
        if self.tool_key_capture {
            let got = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key { key, pressed: true, modifiers, .. } if *key != egui::Key::Escape => {
                        Some(keys::Binding { key: *key, ctrl: modifiers.command, shift: modifiers.shift, alt: modifiers.alt })
                    }
                    _ => None,
                })
            });
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.tool_key_capture = false;
            } else if let Some(b) = got {
                if let Some(p) = self.tool_props.as_mut() {
                    p.3 = Some(b);
                }
                self.tool_key_capture = false;
            }
            break 'shortcuts;
        }
        // назначение клавиши в окне «Клавиши»: следующее нажатие с модификаторами
        if let Some(action) = self.key_capture {
            let got = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key { key, pressed: true, modifiers, .. } if *key != egui::Key::Escape => {
                        Some(keys::Binding { key: *key, ctrl: modifiers.command, shift: modifiers.shift, alt: modifiers.alt })
                    }
                    _ => None,
                })
            });
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.key_capture = None;
            } else if let Some(b) = got {
                // клавиша снимается с другого действия и с инструментов сетки
                for v in self.keymap.values_mut() {
                    if *v == Some(b) {
                        *v = None;
                    }
                }
                for t in &mut self.brushes {
                    if t.key == Some(b) {
                        t.key = None;
                    }
                }
                self.keymap.insert(action, Some(b));
                self.key_capture = None;
            }
            break 'shortcuts;
        }
        let km = self.keymap.clone();
        // команда клавиш, выбранная в поиске или быстром доступе, — как нажатие
        let forced = self.custom.forced.take();
        let hit = |a: keys::Action| forced == Some(a) || ctx.input(|i| km.get(&a).copied().flatten().is_some_and(|b| b.pressed(i)));
        use keys::Action as A;
        // нажатая в этом кадре клавиша (для временного переключения) и время сочетаний с Ctrl/Alt
        let pressed_key = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, repeat: false, .. } => Some(*key),
                _ => None,
            })
        });
        if ctx.input(|i| (i.modifiers.command || i.modifiers.alt) && i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))) {
            self.last_mod_key = Some(Instant::now());
        }
        if let Some((k, at, undo)) = self.spring {
            if !ctx.input(|i| i.key_down(k)) {
                self.spring = None;
                if at.elapsed() >= Duration::from_millis(self.opts.spring_ms as u64) {
                    match undo {
                        SpringUndo::Tool(t, b) => (self.tool, self.brush) = (t, b),
                        SpringUndo::Color => self.swap_colors(),
                        SpringUndo::Flip => self.view_flip = !self.view_flip,
                        SpringUndo::IgnoreRuler => self.ruler.ignore = !self.ruler.ignore,
                        SpringUndo::Straight => self.straight = !self.straight,
                    }
                }
            }
        }
        // выбрали цвет — «прозрачный цвет» снимается, как в SAI
        if self.hsv != self.prev_hsv {
            self.prev_hsv = self.hsv;
            self.transparent = false;
        }
        // сменили инструмент — набор закончен
        if self.text_edit.is_some() && self.tool != Tool::Text {
            self.finish_text(true);
        }
        // набор надписи на холсте забирает клавиатуру, как поле ввода
        if self.text_edit.is_some() && !ctx.wants_keyboard_input() {
            self.text_keys(ctx);
        }
        let typing = ctx.wants_keyboard_input() || self.text_edit.is_some() || self.viewer.is_some();
        // запасные сочетания: Shift+Ctrl+Z — повтор, Ctrl+Plus — приблизить
        let redo_alt = ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::Z));
        let zoom_alt = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Plus));
        // буфер обмена: Ctrl+C/X приходят событиями egui, Ctrl+V опрашивается (см. clip.rs)
        let (ev_copy, ev_cut, ev_paste) = ctx.input(|i| {
            let has = |f: &dyn Fn(&egui::Event) -> bool| i.events.iter().any(f);
            (has(&|e| matches!(e, egui::Event::Copy)), has(&|e| matches!(e, egui::Event::Cut)), has(&|e| matches!(e, egui::Event::Paste(_))))
        });
        // Ctrl+C/X/V egui забирает себе: если действию оставлено обычное сочетание — по событию
        let is_default = |a: keys::Action, d: &str| km.get(&a).copied().flatten() == keys::Binding::parse(d);
        let ctrl_down = ctx.input(|i| i.modifiers.command);
        let paste = if is_default(A::Paste, "Ctrl+V") { self.clip.paste_pressed(ctrl_down && !typing, ev_paste) } else { hit(A::Paste) };
        let copy = hit(A::Copy) || (ev_copy && is_default(A::Copy, "Ctrl+C"));
        let cut = hit(A::Cut) || (ev_cut && is_default(A::Cut, "Ctrl+X"));
        if !typing && self.live.is_none() {
            if hit(A::Commands) {
                self.custom.palette = Some((String::new(), 0, false));
            }
            if hit(A::QuickAccess) {
                self.custom.show_quick = !self.custom.show_quick;
            }
            if hit(A::Close) {
                self.request_close_view(self.active_view);
            }
            if hit(A::New) {
                self.show_new = true;
            }
            if copy {
                self.copy(false, false);
            }
            if cut {
                self.copy(true, false);
            }
            if paste {
                self.paste();
            }
            if hit(A::FromClipboard) {
                self.canvas_from_clipboard();
            }
            if hit(A::InvertSelection) {
                self.invert_selection();
            }
        }
        if !typing {
            if hit(A::Undo) {
                self.undo();
            }
            if hit(A::Redo) || redo_alt {
                self.redo();
            }
            if hit(A::Open) {
                self.ask_open();
            }
            if hit(A::Save) {
                self.save();
            }
            if hit(A::SaveAs) {
                self.ask_save_as();
            }
        }
        let nudge_cut = ctx.input(|i| i.modifiers.command && !i.modifiers.alt);
        let nudge = ctx.input(|i| {
            // Alt — сдвиг, Ctrl — вырезать и сдвинуть (как в SAI)
            if i.modifiers.alt == i.modifiers.command {
                return (0, 0);
            }
            let step = if i.modifiers.shift { 10 } else { 1 };
            let mut d = (0, 0);
            if i.key_pressed(egui::Key::ArrowLeft) {
                d.0 -= step;
            }
            if i.key_pressed(egui::Key::ArrowRight) {
                d.0 += step;
            }
            if i.key_pressed(egui::Key::ArrowUp) {
                d.1 -= step;
            }
            if i.key_pressed(egui::Key::ArrowDown) {
                d.1 += step;
            }
            d
        });
        if !typing {
            if hit(A::Ruler) {
                self.toggle_ruler();
            }
            let func_spring = |app: &mut Self, undo: SpringUndo| {
                if let (true, Some(k)) = (app.opts.spring_funcs, pressed_key) {
                    app.spring = Some((k, Instant::now(), undo));
                }
            };
            if hit(A::FlipView) {
                self.view_flip = !self.view_flip;
                func_spring(self, SpringUndo::Flip);
            }
            if hit(A::IgnoreRuler) {
                self.ruler.ignore = !self.ruler.ignore;
                func_spring(self, SpringUndo::IgnoreRuler);
            }
            if hit(A::StraightLine) {
                self.straight = !self.straight;
                func_spring(self, SpringUndo::Straight);
            }
            // как в SAI: Tab — спрятать панели, F11 и Shift+Tab — полный экран
            // Tab egui забирает до нас (raw_input_hook): если «панели» оставлены на Tab — по флагу
            let shift_tab = self.tab_pressed.take();
            let tab = hit(A::TogglePanels) || (shift_tab == Some(false) && is_default(A::TogglePanels, "Tab"));
            let full = hit(A::Fullscreen) || shift_tab == Some(true);
            if tab {
                self.win.panels_hidden = !self.win.panels_hidden;
            }
            if full {
                self.win.fullscreen = !self.win.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.win.fullscreen));
            }
            // как в SAI: Home — положение вида, Ctrl+Alt+0 — масштаб 100 %
            if hit(A::ResetView) {
                self.reset_view_position();
            }
            if hit(A::Zoom100) {
                self.set_zoom(1.0 / self.ppp);
            }
            if hit(A::NewView) {
                self.new_view();
            }
            // команды SAI, у которых по умолчанию нет клавиш (назначаются в «Быстрых клавишах»)
            let cursor = ctx.input(|i| i.pointer.hover_pos()).filter(|p| self.view.contains(*p));
            let at_cursor = |app: &Self| cursor.map(|p| ViewXf::new(app.view, app.zoom, app.offset, app.view_angle, app.view_flip).to_canvas(p));
            if hit(A::TransparentColor) {
                self.transparent = !self.transparent;
            }
            if hit(A::PickMerged) || hit(A::PickLayer) {
                if let Some(c) = at_cursor(self) {
                    let only = self.pick_layer;
                    self.pick_layer = hit(A::PickLayer);
                    self.pick_color(c.x, c.y);
                    self.pick_layer = only;
                    self.transparent = false;
                }
            }
            if hit(A::PrevView) && !self.views.is_empty() {
                self.switch_view((self.active_view + self.views.len() - 1) % self.views.len());
            }
            if hit(A::NextView) && !self.views.is_empty() {
                self.switch_view((self.active_view + 1) % self.views.len());
            }
            if hit(A::CloseAllViews) {
                self.close_all_views();
            }
            let step = self.view.size() * 0.125 / self.zoom;
            for (a, d) in [(A::ScrollUp, Vec2::new(0.0, -step.y)), (A::ScrollDown, Vec2::new(0.0, step.y)), (A::ScrollLeft, Vec2::new(-step.x, 0.0)), (A::ScrollRight, Vec2::new(step.x, 0.0))] {
                if hit(a) {
                    self.offset += d;
                }
            }
            for (a, k) in [(A::ZoomInCursor, 1.25f32), (A::ZoomOutCursor, 0.8)] {
                if hit(a) {
                    match (cursor, at_cursor(self)) {
                        (Some(p), Some(anchor)) => {
                            self.zoom = (self.zoom * k).clamp(0.02, 32.0);
                            let now = ViewXf::new(self.view, self.zoom, self.offset, self.view_angle, self.view_flip).to_canvas(p);
                            self.offset += anchor - now;
                        }
                        _ => self.set_zoom(self.zoom * k),
                    }
                }
            }
            if hit(A::LayerAbove) || hit(A::LayerBelow) {
                self.select_neighbor_layer(hit(A::LayerAbove));
            }
            if hit(A::LayerRaise) || hit(A::LayerLower) {
                self.layer_action(if hit(A::LayerRaise) { LayerAction::Up } else { LayerAction::Down });
            }
            if hit(A::ToggleFolder) {
                self.toggle_folder(ctx);
            }
            if hit(A::LayerFront) {
                self.layer_to_end(true);
            }
            if hit(A::LayerBack) {
                self.layer_to_end(false);
            }
            if hit(A::ShowAlone) {
                self.show_alone();
            }
            if hit(A::MarkFolder) {
                self.mark_folder();
            }
            if hit(A::ToggleMarkedFolder) || hit(A::ShowAloneMarkedFolder) {
                self.marked_folder_visibility(hit(A::ShowAloneMarkedFolder));
            }
            if hit(A::ToggleVisible) {
                if let Some(l) = self.doc.layer_mut(&self.selected) {
                    l.visible = !l.visible;
                    self.refresh_layer(&self.selected.clone());
                    self.dirty = true;
                }
            }
            if hit(A::GrowSel1) || hit(A::ShrinkSel1) {
                self.doc.grow_selection(hit(A::GrowSel1));
                self.sel_dirty = true;
            }
            for (i, a) in [A::Density10, A::Density20, A::Density30, A::Density40, A::Density50, A::Density60, A::Density70, A::Density80, A::Density90, A::Density100].into_iter().enumerate() {
                if hit(a) {
                    self.brushes[self.brush].params.density = (i + 1) as f32 / 10.0;
                }
            }
            if hit(A::RotateCcw) {
                self.rotate_view(-15.0);
            }
            if hit(A::RotateCw) {
                self.rotate_view(15.0);
            }
            if hit(A::ResetRotation) {
                self.rotate_view(0.0);
            }
        }
        let (key_enter, key_esc) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if !typing && self.live.is_none() {
            if hit(A::SwapColors) {
                self.swap_colors();
                if let (true, Some(k)) = (self.opts.spring_color, pressed_key) {
                    self.spring = Some((k, Instant::now(), SpringUndo::Color));
                }
            }
            if hit(A::HueSaturation) {
                self.open_filter(FilterKind::HueSaturation);
            }
            if hit(A::Fill) {
                self.fill_selection();
            }
            if self.gradient.is_some() {
                if key_enter {
                    self.finish_gradient(true);
                } else if key_esc {
                    self.finish_gradient(false);
                }
            }
            if self.line_plot.is_some() {
                if key_enter {
                    self.finish_plot();
                } else if key_esc {
                    self.line_plot = None;
                }
            }
            if self.sel_poly.is_some() {
                if key_enter {
                    self.close_polygon();
                } else if key_esc {
                    self.sel_poly = None;
                }
            }
            let key_t = hit(A::Transform);
            if self.transform.is_some() {
                if key_enter || key_t {
                    self.finish_transform(true);
                } else if key_esc {
                    self.finish_transform(false);
                }
            } else if key_t && self.move_drag.is_none() {
                self.begin_transform();
            }
            if nudge != (0, 0) && self.move_drag.is_none() {
                self.nudge(nudge.0, nudge.1, nudge_cut);
            }
        }
        if !typing && self.live.is_none() && self.sel_drag.is_none() {
            if hit(A::SelectAll) {
                self.select_all();
            }
            if hit(A::Deselect) {
                self.deselect();
            }
            if hit(A::HideSelection) {
                self.show_selection = !self.show_selection;
            }
            let before = (self.tool, self.brush);
            let mut tool_hit = false;
            for (a, t) in [
                (A::Marquee, Tool::Marquee),
                (A::Lasso, Tool::Lasso),
                (A::Wand, Tool::Wand),
                (A::MoveTool, Tool::Move),
                (A::TextTool, Tool::Text),
                (A::HandTool, Tool::Hand),
                (A::RotateTool, Tool::RotateView),
                (A::Picker, Tool::Picker),
                (A::ZoomTool, Tool::Zoom),
                (A::Bucket, Tool::Fill),
            ] {
                if hit(a) {
                    self.tool = t;
                    tool_hit = true;
                }
            }
            // на слое контура карандаш и ластик — перо и ластик контура; узлы и нажим — свои
            let liwk = self.doc.layer(&self.selected).is_some_and(|l| l.vector.as_ref().is_some_and(|v| &v.kind == b"liwk"));
            if liwk {
                for (a, t) in [(A::Pencil, LineTool::Pen), (A::Eraser, LineTool::Eraser), (A::LineEdit, LineTool::Edit), (A::LinePressure, LineTool::Pressure)] {
                    if hit(a) {
                        self.line_tool = t;
                        self.tool = Tool::Brush;
                    }
                }
            }
            for (a, k) in [
                (A::Pencil, ToolKind::Pencil),
                (A::AirBrush, ToolKind::AirBrush),
                (A::Brush, ToolKind::Brush),
                (A::Water, ToolKind::Water),
                (A::Eraser, ToolKind::Eraser),
                (A::Marker, ToolKind::Marker),
                (A::SelPen, ToolKind::SelPen),
                (A::SelEraser, ToolKind::SelErs),
                (A::Gradient, ToolKind::Gradient),
            ] {
                let i = self.brushes.iter().position(|b| b.kind == k);
                if let Some(i) = i.filter(|_| hit(a) && !(liwk && matches!(k, ToolKind::Pencil | ToolKind::Eraser))) {
                    self.brush = i;
                    self.tool = Tool::Brush;
                    tool_hit = true;
                }
            }
            // своя клавиша инструмента сетки («Свойства…», как Shortcut Key в SAI) — важнее общей
            let own = self.brushes.iter().position(|b| b.key.is_some_and(|k| ctx.input(|i| k.pressed(i))));
            if let Some(i) = own {
                self.brush = i;
                self.tool = Tool::Brush;
                tool_hit = true;
            }
            // как в SAI («Настройки»): повторное нажатие — прежний инструмент; удержание —
            // временное переключение до отпускания
            if tool_hit {
                if (self.tool, self.brush) == before {
                    if self.opts.duplex_revert {
                        (self.tool, self.brush) = self.prev_tool;
                        self.prev_tool = before;
                    }
                } else {
                    self.prev_tool = before;
                    if self.opts.spring_tools {
                        if let Some(k) = pressed_key {
                            self.spring = Some((k, Instant::now(), SpringUndo::Tool(before.0, before.1)));
                        }
                    }
                }
            }
            if hit(A::Clear) {
                self.layer_action(LayerAction::Clear);
            }
            if hit(A::Merge) {
                self.layer_action(LayerAction::Merge);
            }
            if hit(A::Transfer) {
                self.layer_action(LayerAction::Transfer);
            }
        }
        if !typing {
            let (bigger, smaller) = (hit(A::SizeUp), hit(A::SizeDown));
            let size = &mut self.brushes[self.brush].params.size;
            let relative = self.opts.size_relative;
            if bigger {
                *size = if relative { (*size * 1.25 * 10.0).round() / 10.0 } else { SIZES.iter().copied().find(|s| *s > *size + 0.01).unwrap_or(*size) }.min(5000.0);
            }
            if smaller {
                *size = if relative { (*size / 1.25 * 10.0).round() / 10.0 } else { SIZES.iter().rev().copied().find(|s| *s < *size - 0.01).unwrap_or(*size) }.max(0.1);
            }
            if bigger || smaller {
                self.size_preview_touch(ctx);
            }
            if hit(A::ZoomIn) || zoom_alt {
                self.set_zoom(self.zoom * 1.25);
            }
            if hit(A::ZoomOut) {
                self.set_zoom(self.zoom / 1.25);
            }
        }
        }

        if let Some(secs) = std::env::var("PAINT_EXIT_AFTER").ok().and_then(|v| v.parse::<f32>().ok()) {
            if self.started.elapsed().as_secs_f32() > secs {
                self.exit_ok = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        // Заголовок окна — имя документа и его размер: снизу эти сведения больше не нужны.
        let title = if self.startup_new {
            format!("GrazySAI {}", env!("CARGO_PKG_VERSION"))
        } else {
            format!(
                "GrazySAI {} — {}{} {}×{}",
                env!("CARGO_PKG_VERSION"),
                self.file_name(),
                if self.dirty { " (*)" } else { "" },
                self.doc.width,
                self.doc.height
            )
        };
        // только при смене: каждая команда окну просит у egui новый кадр, и заголовок в каждом
        // кадре гонял перерисовку без остановки (~130 кадров в секунду в простое)
        if self.last_title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
        // На странице-календаре меню скрыто: оно появляется только после старта холста.
        if !self.startup_new {
            #[cfg(not(target_os = "macos"))]
            egui::TopBottomPanel::top("menu").show(ctx, |ui| self.menu_bar(ui));
        }
        // Пока холст не создан, показывается домашняя страница с календарём работ.
        if self.startup_new {
            // Домашняя страница — календарь работ (перенос календаря Photocraft):
            // слева вкладки «最近»/«未保存» и кнопки, справа поиск/формат/папка.
            let recent: Vec<String> = self.recent.iter().map(|p| p.to_string_lossy().into_owned()).collect();
            let recovery: Vec<(String, String)> = self.recovery.iter().map(|e| (e.file.to_string_lossy().into_owned(), e.title())).collect();
            let data = self.home_calendar.sync(&recent, &recovery);
            let mut home_action: Option<home_calendar::HomeAction> = None;
            egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
                home_action = self.home_calendar.ui(ui, &data);
            });
            if let Some(a) = self.home_calendar.show_preview(ctx) {
                home_action = Some(a);
            }
            if let Some(a) = home_action {
                match a {
                    home_calendar::HomeAction::Open(path) => self.open(PathBuf::from(path)),
                    home_calendar::HomeAction::Restore(path) => {
                        if let Some(e) = self.recovery.iter().find(|e| e.file.to_string_lossy() == path).cloned() {
                            self.restore_recovery(&e);
                        }
                    }
                    home_calendar::HomeAction::RemoveRecent(path) => {
                        self.recent.retain(|p| p.to_string_lossy() != path);
                        self.save_settings();
                    }
                    home_calendar::HomeAction::ClearRecent => {
                        self.recent.clear();
                        self.save_settings();
                    }
                    home_calendar::HomeAction::RemoveRecovery(path) => {
                        if let Some(i) = self.recovery.iter().position(|e| e.file.to_string_lossy() == path) {
                            let e = self.recovery.remove(i);
                            remove_recovery_entry(&e);
                            self.recovery_strip.forget(&e.file);
                        }
                    }
                    home_calendar::HomeAction::NewCanvas => {
                        self.show_new = true;
                        self.home_calendar.close_overlays();
                    }
                    home_calendar::HomeAction::OpenDialog => self.ask_open_native(),
                }
            }
            if self.home_calendar.take_folder_dirty() {
                self.save_settings();
            }
            self.dialogs(ctx);
            return;
        }
        // Нижняя строка окна, как в SAI 2: слева — кнопки холста (отмена, выделение,
        // масштаб, поворот, сглаживание, линейка), справа — сообщение, перо, диск и память.
        let quick_row = !self.win.panels_hidden && self.win.show[4];
        // Высота строки фиксирована: иначе при сворачивании кнопок холста панель
        // становилась ниже и холст прыгал вверх-вниз.
        egui::TopBottomPanel::bottom("status").exact_height(27.0).show_animated(ctx, self.win.show[6] || quick_row, |ui| {
            // Строка заполняет всю высоту панели и центрирует содержимое по вертикали:
            // при сворачивании кнопок холста справа ничего не подпрыгивает.
            ui.horizontal_centered(|ui| {
                // Слева внизу — переключатель строки кнопок холста: щелчок раскрывает,
                // повторный — сворачивает. Стрелка нарисована линиями, без символа из шрифта.
                if !self.win.panels_hidden {
                    let expanded = self.win.show[4];
                    let tip = tr(SHOW_NAMES[4]);
                    let toggle = sai_ui::icon_button(
                        ui,
                        Vec2::splat(18.0),
                        expanded,
                        true,
                        tip,
                        |p, r, c| {
                            let k = r.width().min(r.height()) * 0.42;
                            let ctr = r.center();
                            let pts = if expanded {
                                // раскрыто — стрелка влево (щелчок сворачивает)
                                vec![
                                    ctr + Vec2::new(k * 0.55, -k * 0.8),
                                    ctr + Vec2::new(k * 0.55, k * 0.8),
                                    ctr - Vec2::new(k * 0.8, 0.0),
                                ]
                            } else {
                                // свернуто — стрелка вправо (щелчок раскрывает)
                                vec![
                                    ctr + Vec2::new(-k * 0.55, -k * 0.8),
                                    ctr + Vec2::new(-k * 0.55, k * 0.8),
                                    ctr + Vec2::new(k * 0.8, 0.0),
                                ]
                            };
                            p.add(egui::Shape::convex_polygon(pts, c, egui::Stroke::NONE));
                        },
                    );
                    if toggle.clicked() {
                        self.win.show[4] = !self.win.show[4];
                        self.save_settings();
                    }
                    ui.separator();
                }
                if quick_row {
                    self.quick_bar(ui);
                    ui.separator();
                }
                if !self.win.show[6] {
                    return;
                }
                if let Some(r) = &self.rec {
                    ui.colored_label(Color32::from_rgb(220, 50, 50), format!("● REC {}", recording::size_text(r.bytes()))).on_hover_text(r.path.display().to_string());
                    ui.separator();
                }
                // справа — нажим, диск, память: сообщению — что останется
                let room = (ui.available_width() - 470.0).max(120.0);
                ui.scope(|ui| {
                    ui.set_max_width(room);
                    ui.add(egui::Label::new(&self.status).truncate());
                });
                for note in &self.notes {
                    ui.separator();
                    ui.weak(note);
                }
                // Правая группа заполняет всю высоту строки: иначе при сворачивании
                // кнопок холста она съезжала на пару пикселей вниз.
                let row_h = ui.available_height();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.set_min_height(row_h);
                    let (used, total) = memory_use();
                    let mut v = if total > 0 {
                        used as f32 / total as f32 * 100.0
                    } else {
                        0.0
                    };
                    let text = format!("{:.1}%", v);
                    sai_ui::bar(ui, &mut v, 0.0, 100.0, text, 110.0, false);
                    ui.label(tr("Памяти занято"));
                    ui.separator();
                    // диск истории — раз в 5 секунд, не каждый кадр
                    if self.disk_seen.is_none_or(|(t, _)| t.elapsed() > Duration::from_secs(5)) {
                        self.disk_seen = Some((Instant::now(), disk_use(&std::env::temp_dir())));
                    }
                    if let Some((_, Some((used, total)))) = self.disk_seen {
                        let mut v = used as f32 / total as f32 * 100.0;
                        let text = format!("{:.0}%", v);
                        sai_ui::bar(ui, &mut v, 0.0, 100.0, text, 80.0, false).on_hover_text(tr("Диск, куда уходит история отмены"));
                        ui.label(tr("Диск занят"));
                        ui.separator();
                    }
                    if !self.queue.is_empty() {
                        ui.weak(trf("пересчёт: {0} плиток", &[&self.queue.len()]));
                        ui.separator();
                    }
                    // Только режим планшета и нажим — без длинной подписи источника пера:
                    // «WinTab: нажим 0.00», «Windows Ink: нажим 0.35» или «мышь: нажим 1.00».
                    let mode = {
                        let api = self.pen.lock().map(|s| s.api).unwrap_or("");
                        if !api.is_empty() {
                            api
                        } else if self.last_source.contains("WinTab") {
                            "WinTab"
                        } else if self.last_source.contains("Ink") {
                            "Windows Ink"
                        } else if self.last_source.contains("AppKit") {
                            "AppKit"
                        } else if self.last_source.contains("XInput") {
                            "XInput 2"
                        } else {
                            self.last_source
                        }
                    };
                    let text = trf("{0}: нажим {1}", &[&mode, &format!("{:.2}", self.last_pressure)]);
                    ui.add(egui::Label::new(egui::RichText::new(text).weak()).truncate());
                });
            });
        });
        if (ctx.zoom_factor() - self.win.ui_scale).abs() > 0.001 {
            ctx.set_zoom_factor(self.win.ui_scale);
        }
        let side = |right: bool, id: &'static str| if right { egui::SidePanel::right(id) } else { egui::SidePanel::left(id) };
        let docked = self.win.dock && !self.win.panels_hidden;
        if !self.win.panels_hidden {
            let full = self.win.show;
            // отделённые панели — в своих окнах, в главном их место освобождается
            self.separate_panels(ctx);
            let mut sh = full;
            for (v, sep) in sh.iter_mut().zip(self.win.separate) {
                *v &= !sep;
            }
            // как в SAI: навигатор и слои — с краю окна, цвет и инструменты — ближе к холсту
            if docked {
                // колонки — вкладками в общей области, см. dock_area ниже
            } else if sh[0] || sh[1] {
                side(self.win.layers_right, "layers").exact_width(186.0).resizable(false).show(ctx, |ui| self.right_panel(ui, sh[0], sh[1]));
            }
            if !docked && (sh[2] || sh[3]) {
                side(self.win.tools_right, "tools").exact_width(sai_ui::TOOLS_PANEL_W).resizable(false).show(ctx, |ui| {
                    // настройки кисти бывают выше окна: прокрутка, как у отделённой панели
                    egui::ScrollArea::vertical().id_salt("tools_scroll").auto_shrink([false, true]).show(ui, |ui| self.left_panel(ui, sh[2], sh[3]));
                });
            }
            // Быстрая панель теперь в нижней строке окна — вместе со строкой состояния
            // (см. панель «status» выше), как в SAI 2.
        }
        // Вкладки холстов — сверху, над полем рисования (как в SAI 2): объявляются после
        // колонок, поэтому занимают ширину холста, а не всего окна.
        let mut tab_click = None;
        let mut tab_close = None;
        egui::TopBottomPanel::top("tabs").show_animated(ctx, !self.win.panels_hidden && self.win.show[5], |ui| {
            ui.horizontal(|ui| {
                for i in 0..self.views.len() {
                    let active = i == self.active_view;
                    let v = self.views[i];
                    let (name, dirty) = match &self.tabs[v.canvas] {
                        Some(t) => (t.title(), t.dirty),
                        None => (self.file_name(), self.dirty),
                    };
                    let zoom = if active { self.zoom } else { v.view.zoom };
                    // у холста несколько видов — номер вида, как в SAI
                    let same = self.views.iter().filter(|o| o.canvas == v.canvas).count();
                    let name = if same > 1 { format!("{name} ({})", self.views[..=i].iter().filter(|o| o.canvas == v.canvas).count()) } else { name };
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(180.0, 18.0), egui::Sense::click());
                    let p = ui.painter();
                    p.rect_filled(rect, 0.0, if active { sai_ui::select_bg() } else { sai_ui::gray(236) });
                    p.rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, if active { sai_ui::select_edge() } else { sai_ui::border() }));
                    let label = if dirty { format!("{name} *") } else { name };
                    p.text(rect.left_center() + Vec2::new(6.0, 0.0), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(12.0), sai_ui::ink());
                    p.text(rect.right_center() - Vec2::new(18.0, 0.0), egui::Align2::RIGHT_CENTER, format!("{:.0}%", zoom * self.ppp * 100.0), egui::FontId::proportional(10.0), sai_ui::ink());
                    // крестик закрытия
                    let x = Rect::from_center_size(rect.right_center() - Vec2::new(8.0, 0.0), Vec2::splat(12.0));
                    let over_x = ui.input(|i| i.pointer.hover_pos()).is_some_and(|h| x.contains(h));
                    p.text(x.center(), egui::Align2::CENTER_CENTER, "×", egui::FontId::proportional(12.0), if over_x { Color32::from_rgb(200, 40, 40) } else { sai_ui::ink() });
                    if resp.clicked() {
                        if over_x {
                            tab_close = Some(i);
                        } else {
                            tab_click = Some(i);
                        }
                    }
                    if resp.middle_clicked() {
                        tab_close = Some(i);
                    }
                }
            });
        });
        if let Some(i) = tab_click {
            self.switch_view(i);
        }
        if let Some(i) = tab_close {
            self.request_close_view(i);
        }
        if docked {
            self.dock_area(ctx);
        } else {
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| self.canvas(ui));
        }
        if let Some(mut fv) = self.float_view {
            // плавающий вид рисуется тем же холстом со своим масштабом, сдвигом и поворотом
            let mut open = true;
            let main = (self.zoom, self.offset, self.view_angle, self.view_flip, self.view);
            crate::sai_ui::dialog(tr("Плавающий вид")).id(egui::Id::new("float_view")).open(&mut open).default_size([480.0, 360.0]).resizable(true).padding(egui::Margin::same(0.0)).show(ctx, |ui| {
                (self.zoom, self.offset, self.view_angle, self.view_flip) = (fv.zoom, fv.offset, fv.angle, fv.flip);
                self.drawing_view = 1;
                ui.set_min_size(Vec2::new(160.0, 120.0));
                self.canvas(ui);
                fv = FloatView { zoom: self.zoom, offset: self.offset, angle: self.view_angle, flip: self.view_flip };
                self.drawing_view = 0;
            });
            (self.zoom, self.offset, self.view_angle, self.view_flip, self.view) = main;
            self.float_view = open.then_some(fv);
            if !open && self.input_view == 1 {
                self.input_view = 0;
            }
        }
        self.dialogs(ctx);
        // Отложенные правки панелей (ползунки коррекции, свойства слоёв) — одной пачкой
        // перед рендером, чтобы за кадр не пересчитывать холст дважды.
        self.apply_pending_refresh();
        let t = Instant::now();
        self.render_pending(Duration::from_millis(12));
        self.update_hold();
        // Кружок кисти — в самом конце: к нему уже не остаётся работы, которая уводила бы
        // его положение назад на кадр. Фигура добавляется в тот же кадр поверх интерфейса.
        self.paint_cursor_end(ctx);
        if let Some(s) = &self.frame_stats {
            let dt = t.elapsed().as_secs_f32() * 1000.0;
            let mut s = s.borrow_mut();
            s.render += dt;
            s.last_render = dt;
        }
        if !self.queue.is_empty() {
            ctx.request_repaint();
        } else if self.prefetch_more {
            let now = Instant::now();
            if let Some(t) = self.view_busy_until.filter(|&t| now < t) {
                // Во время масштабирования не крутим лишние кадры: вернёмся к фону после паузы.
                ctx.request_repaint_after(t - now);
            } else {
                ctx.request_repaint();
            }
        }
        // Виртуальное перо в тестовом режиме: кадры идут сами, как при живом пере
        // (в `raw_input_hook` запрос перерисовки до `egui_ctx.run` теряется).
        if self.virtual_pen.is_some() {
            ctx.request_repaint();
        }
    }
}

/// Новый холст с первым слоем, названным на языке интерфейса.
fn new_document(w: u32, h: u32) -> Document {
    let mut doc = Document::new(w, h);
    if let Some(first) = doc.layers.first_mut() {
        first.name = trf("Слой{0}", &[&1]);
    }
    doc
}

/// Пункт меню: подпись на выбранном языке и клавиша справа.
fn menu_item(label: &'static str, shortcut: &str) -> egui::Button<'static> {
    let b = menu_icons::button(label);
    if keys::hints() {
        b.shortcut_text(shortcut.to_string())
    } else {
        b
    }
}

fn main() -> eframe::Result {
    // На Wayland перо доходит до окна только через XWayland (см. pen.rs), поэтому открываемся там.
    // PAINT_RS_WAYLAND=1 оставляет родной Wayland — без нажима пера.
    #[cfg(xdg)]
    if std::env::var_os("DISPLAY").is_some() && std::env::var_os("PAINT_RS_WAYLAND").is_none() {
        std::env::remove_var("WAYLAND_DISPLAY");
        std::env::remove_var("WAYLAND_SOCKET");
    }
    // Сбой — в crash.log папки настроек (в Windows консоли нет, иначе причину не узнать).
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let log = settings::dir().unwrap_or_else(std::env::temp_dir).join("crash.log");
        let text = format!(
            "GrazySAI {} ({} {})\n{info}\n{}\n\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            std::backtrace::Backtrace::force_capture()
        );
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
            let _ = f.write_all(text.as_bytes());
        }
        default_hook(info);
    }));
    // самопроверка без окна (для проверки на другой машине): отчёт в файл и код выхода
    if std::env::args().nth(1).as_deref() == Some("--self-test") {
        let ok = self_test::run(std::env::args().nth(2).map(PathBuf::from));
        std::process::exit(if ok { 0 } else { 1 });
    }
    let path = std::env::args().nth(1).map(PathBuf::from);
    // Язык: PAINT_LANG, иначе выбранный в меню, иначе язык системы.
    let lang = std::env::var("PAINT_LANG")
        .ok()
        .or_else(|| settings::Settings::load().str("lang").map(str::to_string))
        .unwrap_or_else(|| i18n::system().to_string());
    i18n::set(&lang);
    // Окно по умолчанию рисует wgpu (Metal / Vulkan / DirectX 12). OpenGL — только запасной
    // вариант: его включаем, если wgpu не смог запуститься, и больше по умолчанию не трогаем.
    // `PAINT_RENDERER=glow` — принудительно для проверки запасного пути.
    let forced = std::env::var("PAINT_RENDERER").ok();
    if forced.as_deref() == Some("glow") {
        let res = run_with(eframe::Renderer::Glow, path);
        dlog::flush();
        return res;
    }
    // Метка на время первых кадров: если wgpu уронит программу, следующий запуск поднимется
    // через OpenGL, а не будет падать снова.
    let marker = settings::dir().map(|d| d.join("wgpu-starting"));
    if marker.as_ref().is_some_and(|m| m.exists()) {
        eprintln!("прошлый запуск через wgpu не удался, отрисовка через OpenGL");
        if let Some(m) = &marker {
            let _ = std::fs::remove_file(m);
        }
        return run_with(eframe::Renderer::Glow, path);
    }
    if let Some(m) = &marker {
        let _ = std::fs::write(m, b"");
    }
    let res = run_with(eframe::Renderer::Wgpu, path.clone());
    dlog::flush();
    match res {
        Ok(()) => {
            if let Some(m) = &marker {
                let _ = std::fs::remove_file(m);
            }
            Ok(())
        }
        Err(e) => {
            if let Some(m) = &marker {
                let _ = std::fs::remove_file(m);
            }
            eprintln!("wgpu не запустился ({e}), отрисовка через OpenGL");
            // winit не создаёт цикл событий второй раз в одном процессе — запускаем себя заново
            if let Ok(exe) = std::env::current_exe() {
                let mut cmd = std::process::Command::new(exe);
                if let Some(p) = &path {
                    cmd.arg(p);
                }
                cmd.env("PAINT_RENDERER", "glow");
                if cmd.spawn().is_ok() {
                    return Ok(());
                }
            }
            Err(e)
        }
    }
}

/// Миниатюра для сетки отпечатков в окне параметров кисти: силуэт отпечатка (чёрный, а у
/// цветного набора — его цвет) с альфой отпечатка. Пустое имя — «круг» (тип `tip = None`).
fn tip_grid_image(name: &str) -> egui::ColorImage {
    const N: usize = 64;
    if name.is_empty() {
        let mut px = vec![0u8; N * N * 4];
        let c = N as f32 / 2.0;
        let r = N as f32 / 2.0 - 4.0;
        for y in 0..N {
            for x in 0..N {
                let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
                px[(y * N + x) * 4 + 3] = ((r - d + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
        return egui::ColorImage::from_rgba_unmultiplied([N, N], &px);
    }
    let Some(st) = paint_core::paper::stamp_of(name) else {
        return egui::ColorImage::from_rgba_unmultiplied([1, 1], &[0, 0, 0, 0]);
    };
    let (w, h) = (st.width.max(1), st.height.max(1));
    let mut px = vec![0u8; w * h * 4];
    for i in 0..(w * h).min(st.alpha.len()) {
        let c = st.color.as_ref().and_then(|v| v.get(i)).copied().unwrap_or([0, 0, 0]);
        px[i * 4] = c[0];
        px[i * 4 + 1] = c[1];
        px[i * 4 + 2] = c[2];
        px[i * 4 + 3] = st.alpha[i];
    }
    egui::ColorImage::from_rgba_unmultiplied([w, h], &px)
}

/// Значок для заголовка окна и панели задач: берём самую крупную PNG-запись
/// из `app.ico` (того же, что вшит в exe). Без этого eframe рисует свой «e».
fn window_icon() -> Option<egui::IconData> {
    const ICO: &[u8] = include_bytes!("../app.ico");
    if ICO.len() < 6 || ICO[2] != 1 {
        return None;
    }
    let count = u16::from_le_bytes([ICO[4], ICO[5]]) as usize;
    let mut best: Option<(u32, &[u8])> = None;
    for i in 0..count {
        let o = 6 + i * 16;
        if o + 16 > ICO.len() {
            break;
        }
        let w = if ICO[o] == 0 { 256 } else { u32::from(ICO[o]) };
        let at = |k: usize| u32::from_le_bytes([ICO[k], ICO[k + 1], ICO[k + 2], ICO[k + 3]]);
        let size = at(o + 8) as usize;
        let off = at(o + 12) as usize;
        if off + size > ICO.len() {
            continue;
        }
        let data = &ICO[off..off + size];
        if data.starts_with(&[0x89, b'P', b'N', b'G']) && best.is_none_or(|(bw, _)| w > bw) {
            best = Some((w, data));
        }
    }
    let (_, png) = best?;
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    Some(egui::IconData {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    })
}

fn run_with(renderer: eframe::Renderer, path: Option<PathBuf>) -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1360.0, 900.0])
        .with_fullscreen(std::env::var_os("PAINT_FULLSCREEN").is_some())
        .with_title("GrazySAI");
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        persist_window: settings::dir().is_some(),
        // без настроек — файл во временной папке, чтобы прогоны проверок не трогали папку eframe
        persistence_path: Some(settings::dir().unwrap_or_else(std::env::temp_dir).join(if settings::dir().is_some() { "window.ron" } else { "grazysai-test-window.ron" })),
        renderer,
        // Для wgpu — только настоящие GPU-бэкенды (Metal / Vulkan / DirectX 12); GL в список
        // не входит. В запасном glow-режиме поле не используется.
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            supported_backends: eframe::wgpu::Backends::PRIMARY,
            // egui-wgpu 默认请求 Limits::default()，其中 max_storage_buffers_per_shader_stage 只有 8；
            // 链式 GPU 调整层布局 gpu_live_chain 一次需要 11 个 storage buffer，创建布局时 wgpu
            // 会校验并直接 panic（启动第一帧就崩，窗口都出不来）。这里改成按适配器实际支持的
            // storage buffer 数量申请，其余上限沿用默认值，保证窗口设备能承载全部 GPU 实时路径。
            device_descriptor: std::sync::Arc::new(|adapter| {
                let base_limits = if adapter.get_info().backend == eframe::wgpu::Backend::Gl {
                    eframe::wgpu::Limits::downlevel_webgl2_defaults()
                } else {
                    eframe::wgpu::Limits::default()
                };
                let adapter_limits = adapter.limits();
                eframe::wgpu::DeviceDescriptor {
                    label: Some("GrazySAI window device"),
                    required_features: eframe::wgpu::Features::default(),
                    required_limits: eframe::wgpu::Limits {
                        max_texture_dimension_2d: base_limits.max_texture_dimension_2d.max(8192).min(adapter_limits.max_texture_dimension_2d),
                        max_storage_buffers_per_shader_stage: base_limits
                            .max_storage_buffers_per_shader_stage
                            .max(adapter_limits.max_storage_buffers_per_shader_stage),
                        ..base_limits
                    },
                    memory_hints: eframe::wgpu::MemoryHints::default(),
                }
            }),
            // Очередь кадров 1 вместо 2: экран показывает кадр на один обмен с видеокартой
            // раньше, поэтому кружок кисти отстаёт от пера вдвое меньше.
            desired_maximum_frame_latency: Some(1),
            // Совсем без ожидания вертикальной синхронизации (ценой разрывов кадра) —
            // только вручную: PAINT_PRESENT=novsync.
            present_mode: if matches!(std::env::var("PAINT_PRESENT").ok().as_deref(), Some("novsync") | Some("immediate")) {
                eframe::wgpu::PresentMode::AutoNoVsync
            } else {
                eframe::wgpu::PresentMode::AutoVsync
            },
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "GrazySAI",
        options,
        Box::new(move |cc| {
            i18n::install_fonts(&cc.egui_ctx);
            let feed = pen::new_feed();
            let mut app = PaintApp::new(path, feed.clone());
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
                    Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
                    _ => 0,
                };
                // кружок кисти берёт положение курсора напрямую из системы, не из событий окна
                app.hwnd = hwnd;
                pen::spawn(feed, cc.egui_ctx.clone(), hwnd, app.opts.wintab);
                mouse_track::start();
            }
            #[cfg(not(windows))]
            pen::spawn(feed, cc.egui_ctx.clone());
            // после настроек: тема берётся из них
            sai_ui::apply_style(&cc.egui_ctx);
            update::cleanup();
            // проверка при запуске — только с настройками (не в прогонах проверок) и если не выключена
            let auto = std::env::var("PAINT_UPDATE_CHECK").map_or(settings::dir().is_some(), |v| v != "off");
            if auto && app.check_updates {
                update::check(&app.update, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}

/// Название пропущенной при переносе возможности на языке интерфейса.
fn tr_skipped(s: &str) -> &str {
    match s {
        "распыление" => tr("распыление"),
        "двойная кисть" => tr("двойная кисть"),
        "форма кончика из картинки" => tr("форма кончика из картинки"),
        "смена цвета по мазку" => tr("смена цвета по мазку"),
        "кайма акварели" => tr("кайма акварели"),
        "толщина кончика" => tr("толщина кончика"),
        "текстура (картинки нет в файле)" => tr("текстура (картинки нет в файле)"),
        "движок кисти (взяты только общие настройки)" => tr("движок кисти (взяты только общие настройки)"),
        "сплюснутый кончик" => tr("сплюснутый кончик"),
        "кончик (файла нет рядом с пресетом и в папках Krita)" => tr("кончик (файла нет рядом с пресетом и в папках Krita)"),
        "вид кончика (векторный или текстовый)" => tr("вид кончика (векторный или текстовый)"),
        "текстура" => tr("текстура"),
        "отражение кончика" => tr("отражение кончика"),
        "разброс непрозрачности" => tr("разброс непрозрачности"),
        "шум" => tr("шум"),
        "бинарные инструменты контура" => tr("бинарные инструменты контура"),
        _ => s,
    }
}

/// Набор для инструмента SAI 2: имя группы (`_N.saitgrp` в той же папке), где он есть, иначе —
/// имя папки (у группы — её имя).
fn sai2_set(path: &std::path::Path) -> String {
    let folder = || path.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let read_group = |p: &std::path::Path| std::fs::read_to_string(p).ok().and_then(|t| paint_brush::sai2_tool::parse_group(&t));
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("saitgrp")) {
        return read_group(path).map_or_else(folder, |g| g.0);
    }
    let Some(id) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok()) else { return folder() };
    let Some(rd) = path.parent().and_then(|d| std::fs::read_dir(d).ok()) else { return folder() };
    let mut groups: Vec<std::path::PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("saitgrp"))).collect();
    groups.sort();
    groups.iter().filter_map(|p| read_group(p)).find(|(_, cells)| cells.iter().any(|c| c.1 == id)).map_or_else(folder, |g| g.0)
}

/// Кисти одного файла для библиотеки: кисти с именами, откуда, что пропущено при переносе.
type Imported = (Vec<(paint_brush::Brush, String)>, &'static str, Vec<&'static str>);

/// Кисть другой программы (CSP, Krita, Photoshop) — кисть GrazySAI: картинки и текстура — в свою
/// папку программы под именем «откуда набор кисть»; `from` — подпись во второй строке ячейки.
fn imported_brush(b: &paint_formats::brush_tip::ImportedBrush, from: &str, set: &str) -> paint_brush::Brush {
        let file = if set.is_empty() { format!("{from} {}", b.name) } else { format!("{from} {set} {}", b.name) };
        let kind = if b.erase {
            ToolKind::Eraser
        } else if b.scatter.is_some() {
            ToolKind::Scatter
        } else if b.mix.is_some() {
            ToolKind::Brush
        } else {
            ToolKind::Pencil
        };
        let mut t = kind.new_tool();
        let step = paint_core::brush::HARDNESS_STEPS.iter().copied().min_by(|x, y| (x - b.hardness).abs().total_cmp(&(y - b.hardness).abs())).unwrap_or(1.0);
        t.params = BrushParams {
            size: b.size,
            min_size: b.size_pressure.unwrap_or(1.0),
            size_by_pressure: b.size_pressure.is_some(),
            density: b.density,
            min_density: b.density_pressure.unwrap_or(1.0),
            density_by_pressure: b.density_pressure.is_some(),
            hardness: step,
            spacing: b.spacing.unwrap_or(0.0),
            mix: b.mix.map(|(blend, dilute)| MixParams::new(blend, dilute, 0.5)),
            scatter: if kind == ToolKind::Scatter { b.scatter } else { t.params.scatter },
            ..t.params
        };
        t.custom = Some(b.name.clone());
        t.extra = from.to_string();
        if let (Some(tex), Some(dir)) = (&b.texture, paint_core::paper::user_dir("brushtex")) {
            let name: String = file.chars().map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' }).collect();
            if std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join(format!("{name}.bmp")), tex.to_bmp())).is_ok() {
                t.grain.tex = TexChoice::File(name);
                t.grain.tex_strength = b.texture_density;
                t.grain.tex_scale = b.texture_scale;
            }
        }
        if let Some(tip) = &b.tip {
            let cells: Vec<paint_core::Stamp> = std::iter::once(tip.clone()).chain(b.tip_more.iter().cloned()).collect();
            if let Ok(name) = paint_core::paper::save_tips(&file, &cells) {
                t.grain.tip = Some(name);
                t.grain.tip_random = b.tip_random;
            }
        }
        t.grain.tip_angle = b.tip_angle;
        t.grain.tip_ratio = b.tip_ratio;
        t.grain.tip_follow = b.tip_follow;
    t.brush
}

/// Сетка размеров кисти, как в SAI: кружок и число, 5 в ряд; `numbers` — только числа. Возвращает
/// выбранный размер.
fn size_grid(ui: &mut egui::Ui, current: f32, numbers: bool, top: bool) -> Option<f32> {
    let rows = (SIZES.len() + 4) / 5;
    let cell_h = if numbers { 24.0 } else { 40.0 };
    // Ряды без кружка (120 тоже с кружком; дальше только числа) — вдвое ниже ряда с кружком.
    let row_h = |row: &[f32]| -> f32 {
        if numbers || row.iter().any(|&s| s <= 120.0) { cell_h } else { cell_h * 0.5 }
    };
    let visible_rows = if top { 2 } else { rows };
    // Явная внешняя рамка: 2 px воздуха внутри и замкнутый контур со всех четырёх сторон.
    let outer_h = if top {
        cell_h * visible_rows as f32 + 4.0
    } else {
        SIZES.chunks(5).map(row_h).sum::<f32>() + 4.0
    };
    let (outer, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), outer_h),
        egui::Sense::hover(),
    );
    let inner = outer.shrink(2.0);
    let mut pick = None;
    ui.painter().rect_filled(outer, 0.0, sai_ui::gray(255));
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
        // режем по родительской области: иначе сетка рисовалась поверх нижней строки,
        // хотя сама панель уже обрезана
        let clip = ui.clip_rect().intersect(inner);
        ui.set_clip_rect(clip);
        // как у SAI: своя полоса прокрутки сбоку, ячейки её не перекрывают; не меньше 3 рядов
        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
        let v = ui.visuals_mut();
        v.extreme_bg_color = sai_ui::gray(240);
        v.widgets.inactive.bg_fill = sai_ui::gray(185);
        v.widgets.hovered.bg_fill = sai_ui::gray(160);
        v.widgets.active.bg_fill = sai_ui::gray(140);

        let mut draw_cells = |ui: &mut egui::Ui, pick: &mut Option<f32>| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let cw = (ui.available_width() / 5.0).floor();
            for row in SIZES.chunks(5) {
                let rh = row_h(row);
                ui.horizontal(|ui| {
                    for &size in row {
                        let sel = (current - size).abs() < 0.01;
                        let r = sai_ui::icon_button(
                            ui,
                            Vec2::new(cw, rh),
                            sel,
                            true,
                            "",
                            |p, r, c| {
                                let with_circle = !numbers && size <= 120.0;
                                if with_circle {
                                    let d = (size.sqrt() * 2.6).clamp(1.0, 22.0);
                                    p.circle_filled(
                                        r.center_top() + Vec2::new(0.0, 13.0),
                                        d / 2.0,
                                        c,
                                    );
                                }
                                let text = if size < 10.0 && size.fract() != 0.0 {
                                    format!("{size:.1}")
                                } else {
                                    format!("{size:.0}")
                                };
                                p.text(
                                    if with_circle { r.center_bottom() } else { r.center() },
                                    if with_circle { egui::Align2::CENTER_BOTTOM } else { egui::Align2::CENTER_CENTER },
                                    text,
                                    egui::FontId::proportional(if with_circle { 10.0 } else { 12.0 }),
                                    c,
                                );
                            },
                        );
                        if r.clicked() {
                            *pick = Some(size);
                        }
                    }
                });
            }
        };

        egui::ScrollArea::vertical()
            // у верхней и нижней сетки свой сдвиг: иначе при переносе наверх
            // сохранялся старый scroll offset и первый ряд прятался под рамкой
            .id_salt(if top { "size_grid_top" } else { "size_grid" })
            .auto_shrink([false, false])
            .min_scrolled_height(inner.height())
            .max_height(inner.height())
            .show(ui, |ui| draw_cells(ui, &mut pick));
    });
    // Контур рисуем поверх содержимого, иначе ScrollArea перекрывает нижнюю грань.
    ui.painter().rect_stroke(outer, 0.0, egui::Stroke::new(1.0_f32, sai_ui::border()));
    pick
}

/// Параметры «Россыпи» (видны, когда раздел раскрыт в настройках кисти).
fn scatter_panel(ui: &mut egui::Ui, sc: &mut paint_core::scatter::ScatterParams, lw: f32, w: f32) {
    // подписи раздела длиннее общих — своя ширина колонки (в немецком и французском иначе режутся)
    let total = lw + w;
    let lw = sai_ui::label_w(
        ui,
        lw,
        &[tr("   Угол по"), tr("   Угол"), tr("   Разброс угла"), tr("   Масштаб формы"), tr("   Разброс размера"), tr("   Разлёт"), tr("   Ш : В"), tr("   Разброс Ш : В"), tr("   Число"), tr("   Разброс числа"), tr("   Основной → фоновый"), tr("   Разброс оттенка"), tr("   Разброс насыщенности"), tr("   Разброс яркости")],
    )
    .min(total * 0.62);
    let w = total - lw;
    let pct = |ui: &mut egui::Ui, label: &str, v: &mut f32, max: f32| {
        sai_ui::row(ui, label, lw, true, |ui| {
            let mut x = *v * 100.0;
            let text = format!("{:.0}%", x);
            if sai_ui::bar(ui, &mut x, 0.0, max * 100.0, text, w, true).changed() {
                *v = (x.round() / 100.0).clamp(0.0, max);
            }
        });
    };
    pct(ui, tr("   Масштаб формы"), &mut sc.scaling, 2.0);
    pct(ui, tr("   Разброс размера"), &mut sc.size_jitter, 1.0);
    pct(ui, tr("   Разлёт"), &mut sc.scattering, 2.0);
    sai_ui::row(ui, tr("   Ш : В"), lw, true, |ui| {
        // ширина : высота как в SAI — 100:100, сжатие по одной из сторон
        let mut t = sc.ratio.ln();
        let (wd, ht) = if sc.ratio <= 1.0 { ((sc.ratio * 100.0).round(), 100.0) } else { (100.0, (100.0 / sc.ratio).round()) };
        if sai_ui::bar(ui, &mut t, 0.01f32.ln(), 100f32.ln(), format!("{wd:.0}:{ht:.0}"), w, true).changed() {
            sc.ratio = t.exp().clamp(0.01, 100.0);
        }
    });
    pct(ui, tr("   Разброс Ш : В"), &mut sc.ratio_jitter, 1.0);
    sai_ui::row(ui, tr("   Число"), lw, true, |ui| {
        let mut v = sc.count as f32;
        if sai_ui::bar(ui, &mut v, 1.0, 20.0, format!("{}", sc.count), w, true).changed() {
            sc.count = v.round().clamp(1.0, 20.0) as u8;
        }
    });
    pct(ui, tr("   Разброс числа"), &mut sc.count_jitter, 1.0);
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut sc.all_directions, tr("Во все стороны"));
        ui.checkbox(&mut sc.gaussian, tr("По Гауссу"));
        ui.checkbox(&mut sc.absolute_size, tr("Размер без нажима")).on_hover_text(tr("Размер форм не зависит от нажима пера"));
        ui.checkbox(&mut sc.int_position, tr("В целых точках"));
    });
}

/// Цветовые разбросы россыпи — отдельная категория «Цвет» в окне параметров кисти.
fn scatter_color_panel(ui: &mut egui::Ui, sc: &mut paint_core::scatter::ScatterParams, lw: f32, w: f32) {
    let total = lw + w;
    let lw = sai_ui::label_w(
        ui,
        lw,
        &[tr("   Основной → фоновый"), tr("   Разброс оттенка"), tr("   Разброс насыщенности"), tr("   Разброс яркости")],
    )
    .min(total * 0.62);
    let w = total - lw;
    let pct = |ui: &mut egui::Ui, label: &str, v: &mut f32, max: f32| {
        sai_ui::row(ui, label, lw, true, |ui| {
            let mut x = *v * 100.0;
            let text = format!("{:.0}%", x);
            if sai_ui::bar(ui, &mut x, 0.0, max * 100.0, text, w, true).changed() {
                *v = (x.round() / 100.0).clamp(0.0, max);
            }
        });
    };
    pct(ui, tr("   Основной → фоновый"), &mut sc.fg_bg_jitter, 1.0);
    pct(ui, tr("   Разброс оттенка"), &mut sc.hue_jitter, 1.0);
    pct(ui, tr("   Разброс насыщенности"), &mut sc.sat_jitter, 1.0);
    pct(ui, tr("   Разброс яркости"), &mut sc.bri_jitter, 1.0);
    ui.checkbox(&mut sc.each_shape, tr("К каждой форме")).on_hover_text(tr("Свой цвет у каждой формы; без флажка — один на весь мазок"));
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn numbered_names_count_up_and_skip_taken() {
        let d = std::env::temp_dir().join(format!("grazysai-num-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(numbered_path(&d.join("рисунок.sai2")), d.join("рисунок_001.sai2"));
        assert_eq!(numbered_path(&d.join("рисунок_009.sai2")), d.join("рисунок_010.sai2"));
        assert_eq!(numbered_path(&d.join("кот_2026_7.psd")), d.join("кот_2026_008.psd"));
        std::fs::write(d.join("лист_002.sai2"), b"x").unwrap();
        assert_eq!(numbered_path(&d.join("лист_001.sai2")), d.join("лист_003.sai2"));
        std::fs::remove_dir_all(d).ok();
    }
    use paint_core::stabilizer::{Level, Stabilizer};

    /// Сглаживание не зависит от того, как часто приходят точки: путь, присланный редкими
    /// склеенными точками (тяжёлая кисть, Windows), после дополнения сглаживается почти так же,
    /// как присланный часто (лёгкий карандаш).
    #[test]
    fn stabilizer_strength_does_not_depend_on_input_rate() {
        // дуга за 1 с; «часто» — 240 точек в секунду, «редко» — 20 кадров по 50 мс
        let at = |t: f32| Pos2::new(100.0 + 400.0 * t, 300.0 + 150.0 * (t * std::f32::consts::PI).sin());
        let run = |frames: &[Vec<Pos2>], dts: &[f32], resample: bool| -> Vec<Pos2> {
            let mut st = Stabilizer::with_level(Level::Plain(15));
            let mut last = (at(0.0), 1.0);
            let mut out = vec![st.push(InputPoint { x: last.0.x, y: last.0.y, pressure: 1.0 })];
            for (moves, dt) in frames.iter().zip(dts) {
                let want = if resample { (dt * 240.0).ceil() as usize } else { 0 };
                let pts = resample_moves(last, moves, 1.0, want);
                last = *pts.last().unwrap();
                out.extend(pts.iter().map(|(p, pr)| st.push(InputPoint { x: p.x, y: p.y, pressure: *pr })));
            }
            out.into_iter().map(|q| Pos2::new(q.x, q.y)).collect()
        };
        let fast: Vec<Vec<Pos2>> = (1..=240).map(|k| vec![at(k as f32 / 240.0)]).collect();
        let slow: Vec<Vec<Pos2>> = (1..=20).map(|k| vec![at(k as f32 / 20.0)]).collect();
        let fast_out = run(&fast, &[1.0 / 240.0; 240], true);
        let slow_out = run(&slow, &[0.05; 20], true);
        assert_eq!(fast_out.len(), slow_out.len());
        // сглаженные линии совпадают с точностью до хорд редкого пути
        let worst = fast_out.iter().zip(&slow_out).map(|(a, b)| a.distance(*b)).fold(0.0, f32::max);
        assert!(worst < 3.0, "расхождение {worst}");
        // без дополнения те же 15 точек сглаживают 0,75 с пути вместо 1/16 с — линия отстаёт
        let raw = run(&slow, &[0.05; 20], false);
        let lag = |out: &[Pos2], k: usize| out[k].distance(at(k as f32 / (out.len() - 1) as f32));
        assert!(lag(&raw, 10) > 50.0, "без дополнения сглаживание сильнее: {}", lag(&raw, 10));
    }
}


/// Menu title: on macOS the whole label, including the "(F)" hint, is set in the CJK system
/// font so the Latin hint has the same height as the hieroglyphs.
fn menu_title(text: String) -> egui::RichText {
    #[cfg(target_os = "macos")]
    {
        egui::RichText::new(text).family(egui::FontFamily::Name("cjk".into()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        egui::RichText::new(text)
    }
}

