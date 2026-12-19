//! Окно «Стиль и коррекция слоя»: стили обычного слоя (обводка, тень, свечение, наложение цвета)
//! и настройки слоя коррекции (карта градиента, уровни, тон и насыщенность, яркость и контраст,
//! постеризация, порог). Правка — сразу на холсте, как у эффекта и бумаги слоя.

use crate::i18n::tr;
use crate::PaintApp;
use eframe::egui::{self, Color32};
use paint_core::adjust::{Adjust, ChromaticAberration, CmykScreen, ColorBalance, ColorBalanceZone, Halftone, HalftoneShape, LineArt, LineArtBlend, Stop};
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
        Adjust::CmykScreenPrint(_) => tr("CMYK"),
        Adjust::LineArt(_) => tr("Line Art"),
        Adjust::Halftone(_) => tr("Halftone"),
        Adjust::ChromaticAberration(_) => tr("Дисперсия"),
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
        Adjust::ColorBalance(_) => Some("adjust.last.balance"),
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
        Adjust::ColorBalance(_) => Adjust::ColorBalance(ColorBalance::default()),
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
        let path = self.selected.clone();
        let title = self.doc.layer(&path).and_then(|l| l.adjust.as_ref()).map_or(tr("Стиль и коррекция слоя"), adjust_name);
        egui::Window::new(title).id(egui::Id::new("layer_style")).open(&mut open).min_width(240.0).max_width(240.0).default_width(240.0).resizable(false).show(ctx, |ui| {
            ui.set_min_width(224.0);
            ui.set_max_width(224.0);
            let Some(layer) = self.doc.layer_mut(&path) else { return };
            if let Some(a) = layer.adjust.as_mut() {
                let kind = adjust_name(a);
                if layer.name != kind {
                    ui.label(egui::RichText::new(&layer.name).small());
                }
                let mut reset = false;
                match a {
                    Adjust::GradientMap(stops) => {
                        let w = ui.available_width().min(300.0);
                        gradient_bar(ui, stops, w);
                        let mut remove = None;
                        for (i, s) in stops.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                changed |= ui.color_edit_button_srgb(&mut s.color).changed();
                                changed |= ui.add(egui::Slider::new(&mut s.at, 0.0..=1.0).fixed_decimals(2)).changed();
                                if ui.small_button(egui_phosphor::regular::X).on_hover_text(tr("Убрать узел")).clicked() {
                                    remove = Some(i);
                                }
                            });
                        }
                        if let Some(i) = remove.filter(|_| stops.len() > 2) {
                            stops.remove(i);
                            changed = true;
                        }
                        ui.horizontal(|ui| {
                            if ui.button(tr("Добавить узел")).clicked() {
                                let c = Adjust::gradient_at(stops, 0.5).map(|v| (v * 255.0).round() as u8);
                                stops.push(Stop { at: 0.5, color: c });
                                changed = true;
                            }
                            if ui.button(tr("Обратить")).clicked() {
                                for s in stops.iter_mut() {
                                    s.at = 1.0 - s.at;
                                }
                                changed = true;
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            for (name, p) in presets() {
                                if ui.button(tr(name)).clicked() {
                                    *stops = p;
                                    changed = true;
                                }
                            }
                        });
                        if changed {
                            stops.sort_by(|a, b| a.at.total_cmp(&b.at));
                        }
                    }
                    Adjust::Levels(l) => {
                        changed |= adjust_u8_bar(ui, tr("вход: чёрное"), &mut l.in_black, 0, 254);
                        changed |= adjust_u8_bar(ui, tr("вход: белое"), &mut l.in_white, 1, 255);
                        let mut gamma = l.gamma as f32;
                        if adjust_bar(ui, tr("гамма"), &mut gamma, 0.1, 10.0, 2, 0.01) {
                            l.gamma = gamma as f64;
                            changed = true;
                        }
                        changed |= adjust_u8_bar(ui, tr("выход: чёрное"), &mut l.out_black, 0, 255);
                        changed |= adjust_u8_bar(ui, tr("выход: белое"), &mut l.out_white, 0, 255);
                    }
                    Adjust::HueSaturation(h) => {
                        changed |= adjust_i32_bar(ui, tr("тон"), &mut h.hue, -180, 180, 1.0);
                        changed |= adjust_i32_bar(ui, tr("насыщенность"), &mut h.saturation, -100, 100, 1.0);
                        changed |= adjust_i32_bar(ui, tr("яркость"), &mut h.luminance, -100, 100, 1.0);
                        changed |= ui.checkbox(&mut h.colorize, tr("окрасить")).changed();
                    }
                    Adjust::BrightnessContrast(b) => {
                        changed |= adjust_i32_bar(ui, tr("яркость"), &mut b.brightness, -100, 100, 1.0);
                        changed |= adjust_i32_bar(ui, tr("контраст"), &mut b.contrast, -100, 100, 1.0);
                        changed |= adjust_i32_bar(ui, tr("глубина цвета"), &mut b.depth, -100, 100, 1.0);
                    }
                    Adjust::Posterize(n) => changed |= adjust_u8_bar(ui, tr("уровней"), n, 2, 64),
                    Adjust::Threshold(t) => changed |= adjust_u8_bar(ui, tr("порог"), t, 1, 255),
                    Adjust::CmykScreenPrint(c) => {
                        changed |= adjust_int_bar(ui, tr("Размер"), &mut c.dot_size, 2.0, 96.0);
                        changed |= adjust_angle_bar(ui, tr("Угол"), &mut c.angle);
                        changed |= adjust_int_bar(ui, "C", &mut c.cyan, -100.0, 100.0);
                        changed |= adjust_int_bar(ui, "M", &mut c.magenta, -100.0, 100.0);
                        changed |= adjust_int_bar(ui, "Y", &mut c.yellow, -100.0, 100.0);
                        changed |= adjust_int_bar(ui, "K", &mut c.black, -100.0, 100.0);
                        ui.separator();
                        if ui.button(tr("Сбросить")).clicked() {
                            reset = true;
                        }
                    }
                    Adjust::LineArt(l) => {
                        changed |= adjust_int_bar(ui, tr("Сила"), &mut l.intensity, 0.0, 300.0);
                        changed |= adjust_int_bar(ui, tr("Резкость"), &mut l.sharpness, 0.0, 100.0);
                        changed |= adjust_int_bar(ui, tr("Толщина"), &mut l.thickness, 1.0, 30.0);
                        changed |= adjust_int_bar(ui, tr("Тени"), &mut l.shadows, 0.0, 100.0);
                        changed |= adjust_int_bar(ui, tr("Средние тона"), &mut l.midtones, 0.0, 100.0);
                        changed |= adjust_int_bar(ui, tr("Светлые тона"), &mut l.highlights, 0.0, 100.0);
                        ui.horizontal(|ui| {
                            ui.label(tr("Цвет"));
                            changed |= ui.color_edit_button_srgb(&mut l.color).changed();
                        });
                        egui::ComboBox::from_id_salt("lineart_blend").selected_text(tr(l.blend.label())).show_ui(ui, |ui| {
                            for b in LineArtBlend::ALL {
                                if ui.selectable_value(&mut l.blend, b, tr(b.label())).clicked() {
                                    changed = true;
                                }
                            }
                        });
                        ui.separator();
                        if ui.button(tr("Сбросить")).clicked() {
                            reset = true;
                        }
                    }
                    Adjust::ChromaticAberration(c) => {
                        changed |= adjust_int_bar(ui, tr("Сила"), &mut c.strength, 0.0, 100.0);
                        changed |= adjust_int_bar(ui, tr("Резкость края"), &mut c.edge_sharpen, 0.0, 100.0);
                        changed |= adjust_angle_bar(ui, tr("Угол"), &mut c.angle);
                        changed |= adjust_int_bar(ui, tr("Углы"), &mut c.corner_boost, 0.0, 100.0);
                        changed |= adjust_int_bar(ui, tr("Размытие в светах"), &mut c.dynamic_blur, 0.0, 100.0);
                        ui.label(egui::RichText::new(tr("Только SSSP")).small());
                        ui.separator();
                        if ui.button(tr("Сбросить")).clicked() {
                            reset = true;
                        }
                    }
                    Adjust::ColorBalance(b) => {
                        let zone = |ui: &mut egui::Ui, name: &'static str, z: &mut ColorBalanceZone, changed: &mut bool| {
                            ui.label(egui::RichText::new(tr(name)).strong());
                            *changed |= adjust_i32_bar(ui, tr("голубой — красный"), &mut z.cyan_red, -100, 100, 1.0);
                            *changed |= adjust_i32_bar(ui, tr("пурпурный — зелёный"), &mut z.magenta_green, -100, 100, 1.0);
                            *changed |= adjust_i32_bar(ui, tr("жёлтый — синий"), &mut z.yellow_blue, -100, 100, 1.0);
                        };
                        zone(ui, "Тени", &mut b.shadows, &mut changed);
                        zone(ui, "Средние тона", &mut b.midtones, &mut changed);
                        zone(ui, "Светлые тона", &mut b.highlights, &mut changed);
                        changed |= ui.checkbox(&mut b.preserve_luminosity, tr("Сохранять светлоту")).changed();
                        ui.separator();
                        if ui.button(tr("Сбросить")).clicked() {
                            reset = true;
                        }
                    }
                    Adjust::Halftone(h) => {
                        // Форма точки — первой строкой на всю ширину панели, как в C3.
                        ui.add_enabled_ui(!h.color, |ui| {
                            let w = (ui.available_width() - 2.0).max(48.0);
                            egui::ComboBox::from_id_salt("halftone_shape")
                                .width(w)
                                .selected_text(tr(h.shape.label()))
                                .show_ui(ui, |ui| {
                                    for s in HalftoneShape::ALL {
                                        if ui.selectable_value(&mut h.shape, s, tr(s.label())).clicked() {
                                            changed = true;
                                        }
                                    }
                                });
                        });
                        changed |= adjust_int_bar(ui, tr("Размер"), &mut h.size, 1.0, 180.0);
                        changed |= adjust_angle_bar(ui, tr("Угол"), &mut h.angle);
                        changed |= adjust_int_bar(ui, tr("Плотность"), &mut h.density, 0.0, 100.0);
                        changed |= adjust_int_bar(ui, tr("контраст"), &mut h.contrast, -100.0, 100.0);
                        changed |= adjust_int_bar(ui, tr("яркость"), &mut h.brightness, -100.0, 100.0);
                        changed |= ui.checkbox(&mut h.color, tr("Цветной (CMYK)")).changed();
                        changed |= ui.checkbox(&mut h.preserve_white, tr("Сохранять белый")).changed();
                        if h.color {
                            // В цветном режиме C3 печатает четыре формы CMYK; форма точки,
                            // дрожание и пороги бумаги к этой модели не относятся.
                            ui.label(egui::RichText::new(tr("CMYK: C+M — синий, C+Y — зелёный, M+Y — красный")).small());
                        } else {
                            changed |= adjust_int_bar(ui, tr("Дрожание"), &mut h.jitter, 0.0, 100.0);
                            changed |= adjust_int_bar(ui, tr("Белый"), &mut h.white, 0.0, 100.0);
                            changed |= adjust_int_bar(ui, tr("Чёрный"), &mut h.black, 0.0, 100.0);
                        }
                        ui.separator();
                        if ui.button(tr("Сбросить")).clicked() {
                            reset = true;
                        }
                    }
                    Adjust::Invert => {}
                    Adjust::Unsupported(kind) => {
                        ui.label(egui::RichText::new(format!("C3: {kind}")).monospace());
                        ui.label(egui::RichText::new(tr("Этот вид коррекции C3 пока сохраняется в SSSP как есть и не меняет цвет.")).small());
                    }
                }
                if reset {
                    if let Some(d) = default_adjust(a) {
                        *a = d;
                        changed = true;
                    }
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
        Adjust::CmykScreenPrint(CmykScreen::default()),
        Adjust::LineArt(LineArt::default()),
        Adjust::Halftone({
            let mut h = Halftone::default();
            h.size = h.size.round();
            h
        }),
        Adjust::ChromaticAberration(ChromaticAberration::default()),
        Adjust::ColorBalance(ColorBalance::default()),
    ]
}
