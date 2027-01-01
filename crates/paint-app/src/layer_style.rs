//! Окно «Стиль и коррекция слоя»: стили обычного слоя (обводка, тень, свечение, наложение цвета)
//! и настройки слоя коррекции (карта градиента, уровни, тон и насыщенность, яркость и контраст,
//! постеризация, порог). Правка — сразу на холсте, как у эффекта и бумаги слоя.

use crate::i18n::tr;
use crate::PaintApp;
use eframe::egui::{self, Color32};
use paint_core::adjust::{Adjust, ChromaticAberration, CmykScreen, ColorBalance, ColorBalanceZone, CurvePoint, Curves, Details, Halftone, HalftoneShape, LineArt, LineArtBlend, Stop};
use paint_core::filters::{BrightnessContrast, HueSaturation, Levels};
use paint_core::style::{Paint, Stroke, StrokePos};

/// Имя вида коррекции на языке интерфейса.
pub(crate) fn adjust_name(a: &Adjust) -> &'static str {
    match a {
        Adjust::GradientMap(_) => tr("Карта градиента"),
        Adjust::Levels(_) => tr("Уровни"),
        Adjust::HueSaturation(_) => tr("Тон и насыщенность"),
        Adjust::BrightnessContrast(_) => tr("Яркость и контраст"),
        Adjust::Invert => tr("Инверсия"),
        Adjust::Posterize(_) => tr("Постеризация"),
        Adjust::Threshold(_) => tr("Порог"),
        Adjust::Curves(_) => tr("Кривые"),
        Adjust::CmykScreenPrint(_) => tr("CMYK"),
        Adjust::LineArt(_) => tr("Line Art"),
        Adjust::Halftone(_) => tr("Halftone"),
        Adjust::ChromaticAberration(_) => tr("Дисперсия"),
        Adjust::Details(_) => tr("Детали"),
        Adjust::ColorBalance(_) => tr("Цветовой баланс"),
        Adjust::Unsupported(_) => tr("Коррекция C3"),
    }
}

/// Полные числа этих коррекций сохраняет только SSSP.
pub(crate) fn sssp_only(a: &Adjust) -> bool {
    a.sssp_only()
}

/// Готовые карты градиента: имя и узлы.
fn presets() -> Vec<(&'static str, Vec<Stop>)> {
    let s = |at: f32, c: [u8; 3]| Stop { at, color: c };
    vec![
        ("Чёрно-белая", vec![s(0.0, [0, 0, 0]), s(1.0, [255, 255, 255])]),
        ("Сепия", vec![s(0.0, [30, 18, 8]), s(0.5, [150, 105, 60]), s(1.0, [255, 240, 210])]),
        ("Закат", vec![s(0.0, [40, 10, 70]), s(0.45, [220, 60, 60]), s(0.8, [255, 170, 60]), s(1.0, [255, 245, 200])]),
        ("Ночь", vec![s(0.0, [5, 5, 25]), s(0.6, [40, 70, 140]), s(1.0, [200, 230, 255])]),
        ("Мята", vec![s(0.0, [10, 40, 50]), s(0.6, [70, 180, 150]), s(1.0, [235, 255, 240])]),
    ]
}

/// Полоса градиента для показа.
fn gradient_bar(ui: &mut egui::Ui, stops: &[Stop], w: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 16.0), egui::Sense::hover());
    let p = ui.painter();
    let n = 64;
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32;
        let c = Adjust::gradient_at(stops, t).map(|v| (v * 255.0).round() as u8);
        let x0 = rect.left() + rect.width() * i as f32 / n as f32;
        let x1 = rect.left() + rect.width() * (i + 1) as f32 / n as f32 + 0.5;
        p.rect_filled(egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x1, rect.bottom())), 0.0, Color32::from_rgb(c[0], c[1], c[2]));
    }
    p.rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, Color32::GRAY));
}

/// Цвет кривой в графике: 0 — общая (RGB), 1–3 — R, G, B.
fn curve_color(ch: usize) -> Color32 {
    match ch {
        0 => Color32::from_rgb(235, 235, 235),
        1 => Color32::from_rgb(255, 100, 100),
        2 => Color32::from_rgb(110, 220, 120),
        _ => Color32::from_rgb(110, 160, 255),
    }
}

#[derive(Clone, Copy)]
struct CurvesState {
    channel: usize,
    selected: Option<usize>,
    dragging: bool,
}

/// График кривых: общая кривая (RGB) и отдельные R, G, B, как в PhotoCraft.
/// Щелчок по полю добавляет узел, перетаскивание двигает, правый клик или двойной
/// щелчок по внутреннему узлу убирает его. Концы закреплены по краям шкалы.
pub(crate) fn curves_editor(ui: &mut egui::Ui, c: &mut Curves, changed: &mut bool) {
    curves_editor_mode(ui, c, changed, false, true, "curves_editor", None);
}

/// Кривая силы холста в том же виде и с теми же вкладками RGB/R/G/B, но ровно с 4 узлами:
/// узлы только перетаскиваются, щелчок по полю не добавляет и не удаляет узлы.
pub(crate) fn curves_editor_fixed4(ui: &mut egui::Ui, c: &mut Curves, changed: &mut bool, enabled: bool, side: f32) {
    curves_editor_mode(ui, c, changed, true, enabled, "canvas_strength_curves_editor", Some(side));
}

fn curves_editor_mode(ui: &mut egui::Ui, c: &mut Curves, changed: &mut bool, fixed_four: bool, enabled: bool, id_salt: &str, side_override: Option<f32>) {
    let id = ui.make_persistent_id(id_salt);
    let mut st = ui
        .data(|d| d.get_temp::<CurvesState>(id))
        .unwrap_or(CurvesState { channel: 0, selected: None, dragging: false });
    if st.channel > 3 {
        st.channel = 0;
    }
    ui.horizontal(|ui| {
        for (i, name) in ["RGB", "R", "G", "B"].iter().enumerate() {
            let text = egui::RichText::new(*name).color(curve_color(i)).strong();
            if enabled && ui.selectable_label(st.channel == i, text).clicked() && st.channel != i {
                st.channel = i;
                st.selected = None;
                st.dragging = false;
            }
        }
    });
    let side = side_override.unwrap_or_else(|| ui.available_width().max(120.0));
    let (rect, _resp) = ui.allocate_exact_size(
        egui::vec2(side, side),
        if enabled { egui::Sense::click_and_drag() } else { egui::Sense::hover() },
    );
    let to_uv = |pos: egui::Pos2| -> (f32, f32) {
        (((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0), (1.0 - (pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0))
    };
    let snap = |v: f32| (v * 255.0).round() / 255.0;
    let nearest = |pts: &[CurvePoint], pos: egui::Pos2| -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for (i, p) in pts.iter().enumerate() {
            let s = egui::pos2(rect.left() + p.input * rect.width(), rect.bottom() - p.output * rect.height());
            let d = s.distance(pos);
            if d <= 12.0 && best.map_or(true, |(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        best.map(|(i, _)| i)
    };
    let ptr = ui.input(|i| i.pointer.interact_pos());
    let pressed = ui.input(|i| i.pointer.primary_pressed());
    let down = ui.input(|i| i.pointer.primary_down());
    let released = ui.input(|i| i.pointer.primary_released());
    let secondary = ui.input(|i| i.pointer.secondary_pressed());
    let double = ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
    let inside = ptr.is_some_and(|p| rect.contains(p));
    if !enabled {
        st.dragging = false;
    }
    if enabled {
        let points: &mut Vec<CurvePoint> = if st.channel == 0 { &mut c.master } else { &mut c.per_channel[st.channel - 1] };
        if fixed_four {
            if points.len() != paint_core::paper::CURVE_POINTS {
                *points = paint_core::paper::sanitize_curve(points);
                st.selected = None;
                st.dragging = false;
            }
        } else if points.len() < 2 {
            *points = paint_core::curves::identity_points();
        }
        let mut removed_now = false;
        if !fixed_four && (double || secondary) && inside {
            if let Some(pos) = ptr {
                if let Some(i) = nearest(points, pos) {
                    if i > 0 && i + 1 < points.len() {
                        points.remove(i);
                        st.selected = None;
                        st.dragging = false;
                        *changed = true;
                        removed_now = true;
                    }
                }
            }
        }
        if pressed && inside && !double && !removed_now {
            if let Some(pos) = ptr {
                if let Some(i) = nearest(points, pos) {
                    st.selected = Some(i);
                    st.dragging = true;
                } else if !fixed_four {
                    let (u, v) = to_uv(pos);
                    let y = snap(v);
                    if let Some(i) = points.iter().position(|p| (p.input - snap(u)).abs() < 1e-4) {
                        st.selected = Some(i);
                        st.dragging = true;
                    } else {
                        let idx = points.partition_point(|p| p.input < snap(u)).clamp(1, points.len());
                        let x = snap(u);
                        let gap = 1.0 / 255.0;
                        if points.len() < 16 && x > points[idx - 1].input + gap * 0.5 && x < points[idx].input - gap * 0.5 {
                            points.insert(idx, CurvePoint::new(x, y));
                            st.selected = Some(idx);
                            st.dragging = true;
                            *changed = true;
                        }
                    }
                }
            }
        }
        if st.dragging && down {
            if let (Some(i), Some(pos)) = (st.selected, ptr) {
                if i < points.len() {
                    let (u, v) = to_uv(pos);
                    let len = points.len();
                    let old = points[i];
                    let mut next = old;
                    next.output = snap(v);
                    if i > 0 && i + 1 < len {
                        let gap = 1.0 / 255.0;
                        let lo = points[i - 1].input + gap;
                        let hi = points[i + 1].input - gap;
                        if lo <= hi {
                            next.input = snap(u).clamp(lo, hi);
                        }
                    }
                    if next != old {
                        points[i] = next;
                        *changed = true;
                    }
                }
            }
        }
        if released || !down {
            st.dragging = false;
        }
        if st.selected.is_some_and(|i| i >= points.len()) {
            st.selected = None;
        }
    }
    // Рисование: сетка, диагональ, все четыре кривые, узлы выбранной.
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, Color32::from_rgb(22, 24, 28));
    let grid = Color32::from_rgba_unmultiplied(255, 255, 255, 26);
    for i in 1..4 {
        let t = i as f32 / 4.0;
        let gx = rect.left() + rect.width() * t;
        let gy = rect.top() + rect.height() * t;
        painter.line_segment([egui::pos2(gx, rect.top()), egui::pos2(gx, rect.bottom())], egui::Stroke::new(1.0_f32, grid));
        painter.line_segment([egui::pos2(rect.left(), gy), egui::pos2(rect.right(), gy)], egui::Stroke::new(1.0_f32, grid));
    }
    painter.line_segment(
        [egui::pos2(rect.left(), rect.bottom()), egui::pos2(rect.right(), rect.top())],
        egui::Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 48)),
    );
    for ch in 0..4 {
        let pts: &[CurvePoint] = if ch == 0 { &c.master } else { &c.per_channel[ch - 1] };
        let col = curve_color(ch);
        let (col, width) = if ch == st.channel {
            (col, 2.0_f32)
        } else {
            (Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 90), 1.0_f32)
        };
        let ys = paint_core::curves::preview_samples(pts);
        let line: Vec<egui::Pos2> = ys
            .iter()
            .enumerate()
            .map(|(k, v)| egui::pos2(rect.left() + k as f32 / 255.0 * rect.width(), rect.bottom() - v * rect.height()))
            .collect();
        painter.add(egui::Shape::line(line, egui::Stroke::new(width, col)));
    }
    let active: &[CurvePoint] = if st.channel == 0 { &c.master } else { &c.per_channel[st.channel - 1] };
    for (i, p) in active.iter().enumerate() {
        let center = egui::pos2(rect.left() + p.input * rect.width(), rect.bottom() - p.output * rect.height());
        let selected = st.selected == Some(i);
        let r = if selected { 5.0 } else { 4.0 };
        let fill = if selected { Color32::from_rgb(255, 210, 90) } else { curve_color(st.channel) };
        painter.circle_filled(center, r, fill);
        painter.circle_stroke(center, r, egui::Stroke::new(1.0_f32, Color32::from_rgb(15, 16, 18)));
    }
    painter.rect_stroke(rect, 4.0, egui::Stroke::new(1.0_f32, Color32::from_gray(85)));
    if let Some(i) = st.selected {
        if let Some(p) = active.get(i) {
            ui.label(
                egui::RichText::new(format!(
                    "X {}   Y {}",
                    (p.input * 255.0).round() as i32,
                    (p.output * 255.0).round() as i32
                ))
                .small(),
            );
        }
    }
    ui.data_mut(|d| d.insert_temp(id, st));
}

/// Строка параметра в общем стиле панелей SAI: подпись слева, полоса и число справа.
pub(crate) fn adjust_i32_bar(ui: &mut egui::Ui, label: &str, value: &mut i32, min: i32, max: i32, step: f32) -> bool {
    let lw = 64.0;
    let mut v = *value as f32;
    let mut changed = false;
    crate::sai_ui::row(ui, label, lw, true, |ui| {
        let text = format!("{}", *value);
        let w = (ui.available_width() - 2.0).max(30.0);
        if crate::sai_ui::bar(ui, &mut v, min as f32, max as f32, text, w, true).changed() {
            let snapped = if step > 0.0 { (v / step).round() * step } else { v };
            let next = (snapped.round() as i32).clamp(min, max);
            if next != *value {
                *value = next;
                changed = true;
            }
        }
    });
    changed
}

fn adjust_u8_bar(ui: &mut egui::Ui, label: &str, value: &mut u8, min: u8, max: u8) -> bool {
    let mut v = *value as i32;
    if adjust_i32_bar(ui, label, &mut v, min as i32, max as i32, 1.0) {
        *value = v.clamp(min as i32, max as i32) as u8;
        true
    } else {
        false
    }
}

fn adjust_angle_bar(ui: &mut egui::Ui, label: &str, value: &mut f32) -> bool {
    let lw = 48.0;
    let mut changed = false;
    crate::sai_ui::row(ui, label, lw, true, |ui| {
        let button_w = 22.0;
        let step_w = 20.0;
        let button_gap = ui.spacing().item_spacing.x;
        let fixed_w = button_w * 3.0 + step_w * 2.0 + button_gap * 6.0;
        let w = (ui.available_width() - fixed_w - 2.0).max(30.0);
        let mut v = value.round().clamp(0.0, 180.0);
        // как в C3: сначала готовые углы, потом полоса
        for preset in [0.0f32, 45.0, 90.0] {
            let resp = ui.add_sized(
                [button_w, crate::sai_ui::CTRL_H],
                egui::Button::new(egui::RichText::new(format!("{preset:.0}")).size(10.0)),
            );
            if resp.clicked() {
                v = preset;
            }
        }
        let dec = step_button(ui, "−", step_w);
        let text = format!("{v:.0}");
        if crate::sai_ui::bar(ui, &mut v, 0.0, 180.0, text, w, true).changed() {
            v = v.round();
        }
        let inc = step_button(ui, "+", step_w);
        if dec {
            v = (v - 1.0).clamp(0.0, 180.0);
        }
        if inc {
            v = (v + 1.0).clamp(0.0, 180.0);
        }
        if v != *value {
            *value = v;
            changed = true;
        }
    });
    changed
}

/// Целая полоса с кнопками «−» и «+» по краям (шаг 1, без дробной части).
fn adjust_int_bar(ui: &mut egui::Ui, label: &str, value: &mut f32, min: f32, max: f32) -> bool {
    let mut changed = false;
    crate::sai_ui::row(ui, label, 48.0, true, |ui| {
        let button_w = 20.0;
        let gap = ui.spacing().item_spacing.x;
        let w = (ui.available_width() - 2.0 * (button_w + gap) - 2.0).max(30.0);
        let mut v = value.round().clamp(min, max);
        if v != *value {
            *value = v;
            changed = true;
        }
        let dec = step_button(ui, "−", button_w);
        let text = format!("{v:.0}");
        let resp = crate::sai_ui::bar(ui, &mut v, min, max, text, w, true);
        let inc = step_button(ui, "+", button_w);
        if dec {
            v = (v - 1.0).clamp(min, max);
        }
        if inc {
            v = (v + 1.0).clamp(min, max);
        }
        if resp.changed() {
            v = v.round().clamp(min, max);
        }
        if v != *value {
            *value = v;
            changed = true;
        }
    });
    changed
}

fn step_button(ui: &mut egui::Ui, text: &str, w: f32) -> bool {
    ui.add_sized([w, crate::sai_ui::CTRL_H], egui::Button::new(egui::RichText::new(text).size(12.0))).clicked()
}

fn adjust_bar(ui: &mut egui::Ui, label: &str, value: &mut f32, min: f32, max: f32, decimals: usize, step: f32) -> bool {
    let mut changed = false;
    let lw = 64.0;
    crate::sai_ui::row(ui, label, lw, true, |ui| {
        let mut v = *value;
        let text = format!("{:.*}", decimals, v);
        let w = (ui.available_width() - 2.0).max(30.0);
        if crate::sai_ui::bar(ui, &mut v, min, max, text, w, true).changed() {
            let snapped = if step > 0.0 { (v / step).round() * step } else { v };
            *value = snapped.clamp(min, max);
            changed = true;
        }
    });
    changed
}

fn paint_row(ui: &mut egui::Ui, p: &mut Paint) -> bool {
    let mut changed = ui.color_edit_button_srgb(&mut p.color).changed();
    changed |= ui.add(egui::Slider::new(&mut p.opacity, 0..=100).text(tr("непрозрачность"))).changed();
    changed
}

/// Последние числа каждой из трёх коррекций C3: новые слои получают их, а не заводские.
static LAST_ADJUSTS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<&'static str, Adjust>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn last_key(a: &Adjust) -> Option<&'static str> {
    match a {
        Adjust::CmykScreenPrint(_) => Some("adjust.last.cmyk"),
        Adjust::LineArt(_) => Some("adjust.last.lineart"),
        Adjust::Halftone(_) => Some("adjust.last.halftone"),
        Adjust::ChromaticAberration(_) => Some("adjust.last.chromatic"),
        Adjust::Details(_) => Some("adjust.last.details"),
        Adjust::ColorBalance(_) => Some("adjust.last.balance"),
        Adjust::Curves(_) => Some("adjust.last.curves"),
        _ => None,
    }
}

fn last_adjust(default: Adjust) -> Adjust {
    let Some(key) = last_key(&default) else { return default };
    if let Ok(map) = LAST_ADJUSTS.lock() {
        if let Some(a) = map.get(key) {
            return a.clone();
        }
    }
    use crate::settings::{Settings, SettingsFile};
    if let Some(a) = Settings::load().str(key).and_then(Adjust::from_text) {
        if last_key(&a) == Some(key) {
            if let Ok(mut map) = LAST_ADJUSTS.lock() {
                map.insert(key, a.clone());
            }
            return a;
        }
    }
    default
}

fn remember_adjust(a: &Adjust) {
    let Some(key) = last_key(a) else { return };
    if let Ok(mut map) = LAST_ADJUSTS.lock() {
        map.insert(key, a.clone());
    }
}

pub(crate) fn save_last_adjusts() {
    use crate::settings::{Settings, SettingsFile};
    let Ok(map) = LAST_ADJUSTS.lock() else { return };
    if map.is_empty() {
        return;
    }
    let mut s = Settings::load();
    for (k, v) in map.iter() {
        s.set(k, v.to_text());
    }
    s.save();
}

/// Заводские числа: у Halftone период 180/32 = 5.625, а в окне только целые — 6.
fn default_adjust(a: &Adjust) -> Option<Adjust> {
    Some(match a {
        Adjust::CmykScreenPrint(_) => Adjust::CmykScreenPrint(CmykScreen::default()),
        Adjust::LineArt(_) => Adjust::LineArt(LineArt::default()),
        Adjust::ChromaticAberration(_) => Adjust::ChromaticAberration(ChromaticAberration::default()),
        Adjust::Details(_) => Adjust::Details(Details::default()),
        Adjust::ColorBalance(_) => Adjust::ColorBalance(ColorBalance::default()),
        Adjust::Curves(_) => Adjust::Curves(Curves::default()),
        Adjust::Halftone(_) => {
            let mut h = Halftone::default();
            h.size = h.size.round();
            Adjust::Halftone(h)
        }
        _ => return None,
    })
}

impl PaintApp {
    /// Новый слой коррекции над выбранным; окно настроек открывается сразу.
    pub(crate) fn add_adjust_layer(&mut self, a: Adjust) {
        let a = last_adjust(a);
        self.rec(crate::actions::Step::Adjust(a.to_text()));
        let mut path = self.selected.clone();
        let index = path.pop().map_or(0, |i| i + 1);
        let mut layer = paint_core::layer::Layer::new(adjust_name(&a));
        layer.adjust = Some(a);
        path.push(index);
        let keys = self.doc.insert_layer(&path, layer);
        self.selected = path;
        self.after_structure(keys);
        self.clear_full_tiles();
        self.refresh_all();
        self.show_style = true;
    }

    pub(crate) fn style_window(&mut self, ctx: &egui::Context) {
        if !self.show_style {
            return;
        }
        let mut open = true;
        let mut changed = false;
        let mut bake = false;
        let mut vis_toggled = false;
        let path = self.selected.clone();
        let title = self.doc.layer(&path).and_then(|l| l.adjust.as_ref()).map_or(tr("Стиль и коррекция слоя"), adjust_name);
        let has_adjust = self.doc.layer(&path).is_some_and(|l| l.adjust.is_some());
        let mut dlg = crate::sai_ui::dialog(title).id(egui::Id::new("layer_style")).open(&mut open).resizable(false);
        dlg = if has_adjust { dlg.form().top_frame() } else { dlg.min_width(240.0).max_width(240.0).default_width(240.0) };
        dlg.show(ctx, |ui| {
            if !has_adjust {
                ui.set_min_width(224.0);
                ui.set_max_width(224.0);
            }
            let Some(layer) = self.doc.layer_mut(&path) else { return };
            if let Some(a) = layer.adjust.as_mut() {
                use crate::dialog_form::{inline_button_w, Form, ROW_H, VALUE_AREA_W, VALUE_W};
                let kind = adjust_name(a);
                let mut form = Form::new(ui);
                let mut preview = layer.visible;
                if layer.name != kind {
                    let name = layer.name.clone();
                    form.note(&name);
                }
                match a {
                    Adjust::GradientMap(stops) => {
                        form.custom_centered(48.0, |ui, s| {
                            gradient_bar(ui, stops, VALUE_AREA_W * s);
                            false
                        });
                        let mut remove = None;
                        let n = stops.len();
                        for (i, st) in stops.iter_mut().enumerate() {
                            let label = format!("{:.0}%", st.at * 100.0);
                            form.custom(&label, ROW_H, |ui, s| {
                                let mut ch = false;
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0 * s;
                                    if ui.add_sized([VALUE_W * s, ROW_H * s], |ui: &mut egui::Ui| ui.color_edit_button_srgb(&mut st.color)).changed() {
                                        ch = true;
                                    }
                                    let avail = (ui.available_width() - 34.0 * s).max(40.0 * s);
                                    if ui.add_sized([avail, ROW_H * s], egui::Slider::new(&mut st.at, 0.0..=1.0).fixed_decimals(2)).changed() {
                                        ch = true;
                                    }
                                    if n > 2 && ui.add_sized([28.0 * s, ROW_H * s], egui::Button::new(egui_phosphor::regular::X)).clicked() {
                                        remove = Some(i);
                                        ch = true;
                                    }
                                });
                                ch
                            });
                        }
                        if let Some(i) = remove.filter(|_| stops.len() > 2) {
                            stops.remove(i);
                            form.changed = true;
                        }
                        form.custom("", ROW_H, |ui, s| {
                            let mut ch = false;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0 * s;
                                if inline_button_w(ui, tr("Добавить узел"), 132.0, s) {
                                    let c = Adjust::gradient_at(stops, 0.5).map(|v| (v * 255.0).round() as u8);
                                    stops.push(Stop { at: 0.5, color: c });
                                    ch = true;
                                }
                                if inline_button_w(ui, tr("Обратить"), 92.0, s) {
                                    for st in stops.iter_mut() {
                                        st.at = 1.0 - st.at;
                                    }
                                    ch = true;
                                }
                            });
                            ch
                        });
                        form.custom("", ROW_H, |ui, s| {
                            let mut ch = false;
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(4.0 * s, 4.0 * s);
                                for (name, p) in presets() {
                                    if inline_button_w(ui, tr(name), 80.0, s) {
                                        *stops = p;
                                        ch = true;
                                    }
                                }
                            });
                            ch
                        });
                        if form.changed {
                            stops.sort_by(|a, b| a.at.total_cmp(&b.at));
                        }
                    }
                    Adjust::Levels(l) => {
                        let mut ib = l.in_black as i32;
                        if form.slider_i32(tr("вход: чёрное"), &mut ib, 0..=254, "") {
                            l.in_black = ib.clamp(0, 254) as u8;
                        }
                        let mut iw = l.in_white as i32;
                        if form.slider_i32(tr("вход: белое"), &mut iw, 1..=255, "") {
                            l.in_white = iw.clamp(1, 255) as u8;
                        }
                        form.slider_f64(tr("гамма"), &mut l.gamma, 0.1, 10.0, true, 2, 0.01, "");
                        let mut ob = l.out_black as i32;
                        if form.slider_i32(tr("выход: чёрное"), &mut ob, 0..=255, "") {
                            l.out_black = ob.clamp(0, 255) as u8;
                        }
                        let mut ow = l.out_white as i32;
                        if form.slider_i32(tr("выход: белое"), &mut ow, 0..=255, "") {
                            l.out_white = ow.clamp(0, 255) as u8;
                        }
                    }
                    Adjust::HueSaturation(h) => {
                        form.slider_i32(tr("тон"), &mut h.hue, -180..=180, "");
                        form.slider_i32(tr("насыщенность"), &mut h.saturation, -100..=100, "");
                        form.slider_i32(tr("яркость"), &mut h.luminance, -100..=100, "");
                        form.check(tr("окрасить"), &mut h.colorize);
                    }
                    Adjust::BrightnessContrast(b) => {
                        form.slider_i32(tr("яркость"), &mut b.brightness, -100..=100, "");
                        form.slider_i32(tr("контраст"), &mut b.contrast, -100..=100, "");
                        form.slider_i32(tr("глубина цвета"), &mut b.depth, -100..=100, "");
                    }
                    Adjust::Posterize(n) => {
                        let mut v = *n as i32;
                        if form.slider_i32(tr("уровней"), &mut v, 2..=64, "") {
                            *n = v.clamp(2, 64) as u8;
                        }
                    }
                    Adjust::Threshold(t) => {
                        let mut v = *t as i32;
                        if form.slider_i32(tr("порог"), &mut v, 1..=255, "") {
                            *t = v.clamp(1, 255) as u8;
                        }
                    }
                    Adjust::Curves(c) => {
                        form.custom_centered(380.0, |ui, _s| {
                            let mut ch = false;
                            curves_editor(ui, c, &mut ch);
                            ch
                        });
                    }
                    Adjust::CmykScreenPrint(c) => {
                        form.slider_f32(tr("Размер"), &mut c.dot_size, 2.0, 96.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Угол"), &mut c.angle, 0.0, 180.0, false, 0, 1.0, "°");
                        form.slider_f32("C", &mut c.cyan, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32("M", &mut c.magenta, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32("Y", &mut c.yellow, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32("K", &mut c.black, -100.0, 100.0, false, 0, 1.0, "");
                    }
                    Adjust::LineArt(l) => {
                        form.slider_f32(tr("Сила"), &mut l.intensity, 0.0, 300.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Резкость"), &mut l.sharpness, 0.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Толщина"), &mut l.thickness, 1.0, 30.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Тени"), &mut l.shadows, 0.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Средние тона"), &mut l.midtones, 0.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Светлые тона"), &mut l.highlights, 0.0, 100.0, false, 0, 1.0, "");
                        form.color(tr("Цвет"), &mut l.color);
                        let sel = tr(l.blend.label()).to_string();
                        form.combo(tr("Смешивание"), &sel, |ui| {
                            let mut ch = false;
                            for b in LineArtBlend::ALL {
                                if ui.selectable_value(&mut l.blend, b, tr(b.label())).clicked() {
                                    ch = true;
                                }
                            }
                            ch
                        });
                    }
                    Adjust::ChromaticAberration(c) => {
                        form.slider_f32(tr("Сила"), &mut c.strength, 0.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Резкость края"), &mut c.edge_sharpen, 0.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Угол"), &mut c.angle, -180.0, 180.0, false, 0, 1.0, "°");
                        form.slider_f32(tr("Углы"), &mut c.corner_boost, 0.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Размытие в светах"), &mut c.dynamic_blur, 0.0, 100.0, false, 0, 1.0, "");
                        form.note(tr("Только SSSP"));
                    }
                    Adjust::Details(d) => {
                        form.slider_f32(tr("Резкость"), &mut d.sharpness, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Ясность"), &mut d.clarity, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Убрать дымку"), &mut d.dehaze, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Структура"), &mut d.structure, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Вес центра"), &mut d.center, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("Рельеф"), &mut d.emboss, -100.0, 100.0, false, 0, 1.0, "");
                        form.note(tr("Только SSSP"));
                    }
                    Adjust::ColorBalance(b) => {
                        let zone = |form: &mut Form, name: &'static str, z: &mut ColorBalanceZone| {
                            form.header(tr(name));
                            form.slider_i32(tr("голубой — красный"), &mut z.cyan_red, -100..=100, "");
                            form.slider_i32(tr("пурпурный — зелёный"), &mut z.magenta_green, -100..=100, "");
                            form.slider_i32(tr("жёлтый — синий"), &mut z.yellow_blue, -100..=100, "");
                        };
                        zone(&mut form, "Тени", &mut b.shadows);
                        zone(&mut form, "Средние тона", &mut b.midtones);
                        zone(&mut form, "Светлые тона", &mut b.highlights);
                        form.check(tr("Сохранять светлоту"), &mut b.preserve_luminosity);
                    }
                    Adjust::Halftone(h) => {
                        // Форма точки — первой строкой; в цветном режиме недоступна.
                        let sel = tr(h.shape.label()).to_string();
                        let color = h.color;
                        form.combo(tr("Форма"), &sel, |ui| {
                            let mut ch = false;
                            ui.add_enabled_ui(!color, |ui| {
                                for s in HalftoneShape::ALL {
                                    if ui.selectable_value(&mut h.shape, s, tr(s.label())).clicked() {
                                        ch = true;
                                    }
                                }
                            });
                            ch
                        });
                        form.slider_f32(tr("Размер"), &mut h.size, 1.0, 180.0, false, 1, 0.0, "");
                        form.slider_f32(tr("Угол"), &mut h.angle, 0.0, 180.0, false, 0, 1.0, "°");
                        form.slider_f32(tr("Плотность"), &mut h.density, 0.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("контраст"), &mut h.contrast, -100.0, 100.0, false, 0, 1.0, "");
                        form.slider_f32(tr("яркость"), &mut h.brightness, -100.0, 100.0, false, 0, 1.0, "");
                        form.check(tr("Цветной (CMYK)"), &mut h.color);
                        form.check(tr("Сохранять белый"), &mut h.preserve_white);
                        if h.color {
                            // В цветном режиме C3 печатает четыре формы CMYK; форма точки,
                            // дрожание и пороги бумаги к этой модели не относятся.
                            form.note(tr("CMYK: C+M — синий, C+Y — зелёный, M+Y — красный"));
                        } else {
                            form.slider_f32(tr("Дрожание"), &mut h.jitter, 0.0, 100.0, false, 0, 1.0, "");
                            form.slider_f32(tr("Белый"), &mut h.white, 0.0, 100.0, false, 0, 1.0, "");
                            form.slider_f32(tr("Чёрный"), &mut h.black, 0.0, 100.0, false, 0, 1.0, "");
                        }
                    }
                    Adjust::Invert => {}
                    Adjust::Unsupported(kind) => {
                        let line = format!("C3: {kind}");
                        form.note(&line);
                        form.note(tr("Этот вид коррекции C3 пока сохраняется в SSSP как есть и не меняет цвет."));
                    }
                }
                let foot = form.footer(Some(&mut preview), true, false, false);
                if preview != layer.visible {
                    layer.visible = preview;
                    vis_toggled = true;
                }
                if foot.reset {
                    if let Some(d) = default_adjust(a) {
                        *a = d;
                        changed = true;
                    }
                }
                if form.changed {
                    changed = true;
                }
                if changed {
                    remember_adjust(a);
                }
                return;
            }
            ui.label(egui::RichText::new(&layer.name).strong());
            if layer.children.is_some() || layer.vector.is_some() || layer.scene3d.is_some() {
                ui.label(tr("Стили — только у обычных слоёв"));
                return;
            }
            let st = layer.styles.get_or_insert_with(Default::default);
            let section = |ui: &mut egui::Ui, on: bool, name: &'static str| -> (bool, bool) {
                let mut v = on;
                let c = ui.checkbox(&mut v, tr(name)).changed();
                (v, c)
            };
            // обводка
            let (on, c) = section(ui, st.stroke.is_some(), "Обводка");
            if c {
                st.stroke = on.then_some(Stroke { size: 3, position: StrokePos::Outside, paint: Paint { color: [0, 0, 0], opacity: 100 } });
                changed = true;
            }
            if let Some(s) = st.stroke.as_mut() {
                ui.indent("stroke", |ui| {
                    changed |= ui.add(egui::Slider::new(&mut s.size, 1..=128).text(tr("толщина"))).changed();
                    ui.horizontal(|ui| {
                        ui.label(tr("Положение"));
                        let name = match s.position {
                            StrokePos::Inside => tr("Внутри"),
                            StrokePos::Center => tr("По центру"),
                            StrokePos::Outside => tr("Снаружи"),
                        };
                        egui::ComboBox::from_id_salt("stroke_pos").selected_text(name).show_ui(ui, |ui| {
                            for (p, label) in [(StrokePos::Inside, tr("Внутри")), (StrokePos::Center, tr("По центру")), (StrokePos::Outside, tr("Снаружи"))] {
                                if ui.selectable_label(s.position == p, label).clicked() {
                                    s.position = p;
                                    changed = true;
                                }
                            }
                        });
                    });
                    ui.horizontal(|ui| changed |= paint_row(ui, &mut s.paint));
                });
            }
            let (on, c) = section(ui, st.shadow.is_some(), "Тень");
            if c {
                st.shadow = on.then_some((6, 6, 6, Paint { color: [0, 0, 0], opacity: 50 }));
                changed = true;
            }
            if let Some((dx, dy, b, p)) = st.shadow.as_mut() {
                ui.indent("shadow", |ui| {
                    changed |= ui.add(egui::Slider::new(dx, -64..=64).text(tr("сдвиг X"))).changed();
                    changed |= ui.add(egui::Slider::new(dy, -64..=64).text(tr("сдвиг Y"))).changed();
                    changed |= ui.add(egui::Slider::new(b, 0..=64).text(tr("размытие"))).changed();
                    ui.horizontal(|ui| changed |= paint_row(ui, p));
                });
            }
            let (on, c) = section(ui, st.glow.is_some(), "Свечение");
            if c {
                st.glow = on.then_some((10, Paint { color: [255, 240, 150], opacity: 75 }));
                changed = true;
            }
            if let Some((w, p)) = st.glow.as_mut() {
                ui.indent("glow", |ui| {
                    changed |= ui.add(egui::Slider::new(w, 1..=64).text(tr("размер"))).changed();
                    ui.horizontal(|ui| changed |= paint_row(ui, p));
                });
            }
            let (on, c) = section(ui, st.overlay.is_some(), "Наложение цвета");
            if c {
                st.overlay = on.then_some(Paint { color: [255, 0, 0], opacity: 100 });
                changed = true;
            }
            if let Some(p) = st.overlay.as_mut() {
                ui.indent("overlay", |ui| {
                    ui.horizontal(|ui| changed |= paint_row(ui, p));
                });
            }
            if st.is_empty() {
                layer.styles = None;
            } else {
                ui.separator();
                bake = ui.button(tr("Применить стиль к пикселям")).on_hover_text(tr("Для SAI и PSD: стиль становится рисунком слоя")).clicked();
            }
        });
        if !open {
            save_last_adjusts();
            self.show_style = false;
        }
        if vis_toggled && self.doc.layer(&path).is_some_and(|l| l.adjust.is_some()) {
            // «Предпросмотр» = глаз слоя коррекции: видимость меняется сразу, полный пересчёт.
            self.adjust_version += 1;
            self.pending_refresh_all = true;
            self.pending_adjust_refresh = true;
            self.pending_layer_refresh.push(path.clone());
        }
        if bake {
            let keys = self.doc.bake_styles(&path);
            self.invalidate(keys);
            self.thumbs.remove(path.as_slice());
            self.dirty = true;
        } else if changed {
            // Слой коррекции влияет на весь холст — полный пересчёт (отложенно, одним заходом
            // в конце кадра). Стиль обычного слоя — только его плитки.
            if self.doc.layer(&path).is_some_and(|l| l.adjust.is_some()) {
                self.adjust_version += 1;
                self.pending_refresh_all = true;
                self.pending_adjust_refresh = true;
            } else {
                self.pending_layer_refresh.push(path.clone());
            }
            self.dirty = true;
        }
    }
}

/// Виды слоёв коррекции для меню: имя и слой по умолчанию.
pub(crate) fn kinds() -> Vec<Adjust> {
    vec![
        Adjust::gradient_default(),
        Adjust::Levels(Levels::default()),
        Adjust::HueSaturation(HueSaturation::default()),
        Adjust::BrightnessContrast(BrightnessContrast::default()),
        Adjust::Invert,
        Adjust::Posterize(4),
        Adjust::Threshold(128),
        Adjust::Curves(Curves::default()),
        Adjust::CmykScreenPrint(CmykScreen::default()),
        Adjust::LineArt(LineArt::default()),
        Adjust::Halftone({
            let mut h = Halftone::default();
            h.size = h.size.round();
            h
        }),
        Adjust::ChromaticAberration(ChromaticAberration::default()),
        Adjust::Details(Details::default()),
        Adjust::ColorBalance(ColorBalance::default()),
    ]
}
