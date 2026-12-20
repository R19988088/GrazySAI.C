//! Единая «форма» диалогов фильтров и слоёв коррекции — по эталонному макету панели
//! «Тон и насыщенность»: подпись 91 px, толстая полоса 238 px, поле значения постоянной
//! ширины 82×33 px, крупный флажок 32 px, ниже — пол-строки пустого места и нижний ряд
//! [Предпросмотр] [Сбросить] … [Подтвердить]. Все размеры — в физических пикселях и
//! делятся на `pixels_per_point`, поэтому панель совпадает с макетом на любом масштабе.

use crate::i18n::tr;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use std::ops::RangeInclusive;

/// Внутренняя ширина панели: подпись 91 + полоса 238 + зазор 8 + поле 82 = 419 физ. px.
pub const CONTENT_W: f32 = LABEL_W + SLIDER_W + VALUE_GAP + VALUE_W;
pub const PAD_X: f32 = 20.0;
pub const PAD_Y: f32 = 15.0;
pub const ROW_H: f32 = 33.0;
pub const ROW_PITCH: f32 = 33.33;
pub const LABEL_W: f32 = 91.0;
pub const SLIDER_W: f32 = 238.0;
pub const TRACK_H: f32 = 15.0;
pub const HANDLE_D: f32 = 27.0;
pub const VALUE_GAP: f32 = 8.0;
pub const VALUE_W: f32 = 82.0;
pub const CHECK: f32 = 32.0;
pub const CHECK_GAP: f32 = 6.0;
/// Пол-строки пустого места между содержимым и нижним рядом (как в макете).
pub const BOTTOM_GAP: f32 = ROW_H * 0.5;
pub const RESET_X: f32 = 97.0;
pub const RESET_W: f32 = 76.0;
pub const OK_W: f32 = 107.0;
/// Ширина зоны значений справа от подписи.
pub const VALUE_AREA_W: f32 = CONTENT_W - LABEL_W;

const INK: Color32 = Color32::from_rgb(0x33, 0x33, 0x33);
const TRACK: Color32 = Color32::from_rgb(0xE8, 0xE8, 0xE8);
const BTN_BORDER: Color32 = Color32::from_rgb(0x68, 0x68, 0x68);
const SOFT: Color32 = Color32::from_rgb(0x66, 0x66, 0x66);

/// Что нажали в нижнем ряду формы.
pub struct Footer {
    pub reset: bool,
    pub confirm: bool,
}

/// Подобрать кегль подписи так, чтобы она не залезала на соседний элемент.
pub(crate) fn fit_font(painter: &egui::Painter, text: &str, max_w: f32, base: f32, s: f32) -> FontId {
    let mut size = base;
    loop {
        let g = painter.layout_no_wrap(text.to_owned(), FontId::proportional(size), Color32::WHITE);
        if g.size().x <= max_w || size <= 7.5 {
            return FontId::proportional(size);
        }
        size = (size - 0.25 * s).max(7.5);
    }
}

fn paint_track(painter: &egui::Painter, track: Rect, t: f32, s: f32) {
    painter.rect_filled(track, TRACK_H * 0.5 * s, TRACK);
    let c = Pos2::new(track.left() + t.clamp(0.0, 1.0) * track.width(), track.center().y);
    let hr = HANDLE_D * 0.5 * s;
    painter.circle_filled(c, hr, TRACK);
    painter.circle_stroke(c, hr - 0.75 * s, Stroke::new(1.5 * s, Color32::from_rgb(0x14, 0x14, 0x14)));
}

/// Кнопка панели: «Сбросить» (светлая) или «Подтвердить» / выбранный вариант (серая).
fn paint_button(painter: &egui::Painter, rect: Rect, label: &str, primary: bool, hovered: bool, s: f32) {
    let fill = match (primary, hovered) {
        (true, false) => Color32::from_rgb(0xA7, 0xA7, 0xA7),
        (true, true) => Color32::from_rgb(0xB4, 0xB4, 0xB4),
        (false, false) => Color32::from_rgb(0xEA, 0xEA, 0xEA),
        (false, true) => Color32::from_rgb(0xF3, 0xF3, 0xF3),
    };
    painter.rect_filled(rect, 2.0 * s, fill);
    painter.rect_stroke(rect, 2.0 * s, Stroke::new(1.0 * s, BTN_BORDER));
    let color = if primary { Color32::WHITE } else { INK };
    let font = fit_font(painter, label, rect.width() - 8.0 * s, 12.0, s);
    painter.text(rect.center(), Align2::CENTER_CENTER, label, font, color);
}

/// Небольшая кнопка внутри произвольной строки (та же светлая форма).
pub fn inline_button(ui: &mut Ui, label: &str, s: f32) -> bool {
    inline_button_w(ui, label, RESET_W, s)
}

/// То же, но с заданной шириной в физических px.
pub fn inline_button_w(ui: &mut Ui, label: &str, w_px: f32, s: f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w_px * s, ROW_H * s), Sense::click());
    paint_button(&ui.painter().clone(), rect, label, false, resp.hovered(), s);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Форма диалога: строки добавляются сверху вниз, геометрия фиксирована в физических px.
pub struct Form<'a> {
    ui: &'a mut Ui,
    s: f32,
    seq: usize,
    pub changed: bool,
}

impl<'a> Form<'a> {
    pub fn new(ui: &'a mut Ui) -> Self {
        let s = 1.0 / ui.ctx().pixels_per_point().max(0.1);
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ui.set_max_width(CONTENT_W * s);
        Self { ui, s, seq: 0, changed: false }
    }

    fn next_id(&mut self, tag: &str) -> egui::Id {
        self.seq += 1;
        self.ui.id().with(("dlgform", tag, self.seq))
    }

    fn alloc(&mut self, h_px: f32) -> Rect {
        self.ui.allocate_exact_size(Vec2::new(CONTENT_W * self.s, h_px * self.s), Sense::hover()).0
    }

    fn draw_label(&self, painter: &egui::Painter, left: f32, center_y: f32, label: &str) {
        let font = fit_font(painter, label, (LABEL_W - 4.0) * self.s, 12.0, self.s);
        painter.text(Pos2::new(left, center_y), Align2::LEFT_CENTER, label, font, INK);
    }

    pub fn gap(&mut self, px: f32) {
        self.ui.add_space(px * self.s);
    }

    /// Полоса со значением `i32`: [подпись] [толстая полоса] [поле 82×33].
    pub fn slider_i32(&mut self, label: &str, value: &mut i32, range: RangeInclusive<i32>, suffix: &str) -> bool {
        let s = self.s;
        let rect = self.alloc(ROW_H);
        self.ui.add_space((ROW_PITCH - ROW_H) * s);
        let painter = self.ui.painter().clone();
        let cy = rect.center().y;
        self.draw_label(&painter, rect.left(), cy, label);
        let track = Rect::from_min_size(
            Pos2::new(rect.left() + LABEL_W * s, cy - TRACK_H * 0.5 * s),
            Vec2::new(SLIDER_W * s, TRACK_H * s),
        );
        let hit = Rect::from_min_size(Pos2::new(track.left(), rect.top()), Vec2::new(track.width(), ROW_H * s));
        let id = self.next_id("slider");
        let resp = self.ui.interact(hit, id, Sense::click_and_drag());
        let (lo, hi) = (*range.start() as f64, *range.end() as f64);
        let mut changed = false;
        if (resp.clicked() || resp.dragged()) && hi > lo {
            if let Some(p) = self.ui.ctx().pointer_interact_pos() {
                let t = ((p.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0) as f64;
                let nv = (lo + (hi - lo) * t).round() as i32;
                if nv != *value {
                    *value = nv;
                    changed = true;
                }
            }
        }
        let t = ((*value as f64 - lo) / (hi - lo).max(1.0)).clamp(0.0, 1.0) as f32;
        paint_track(&painter, track, t, s);
        if resp.hovered() || resp.dragged() {
            self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let box_rect = Rect::from_min_size(
            Pos2::new(track.right() + VALUE_GAP * s, rect.top()),
            Vec2::new(VALUE_W * s, ROW_H * s),
        );
        let mut v = *value;
        if self.drag_i32(box_rect, &mut v, range, suffix) && v != *value {
            *value = v;
            changed = true;
        }
        if changed {
            self.changed = true;
        }
        changed
    }

    /// Полоса со значением `f64`: шаг `step` (0 — без округления), `log` — логарифмическая шкала.
    #[allow(clippy::too_many_arguments)]
    pub fn slider_f64(&mut self, label: &str, value: &mut f64, min: f64, max: f64, log: bool, decimals: usize, step: f64, suffix: &str) -> bool {
        let s = self.s;
        let rect = self.alloc(ROW_H);
        self.ui.add_space((ROW_PITCH - ROW_H) * s);
        let painter = self.ui.painter().clone();
        let cy = rect.center().y;
        self.draw_label(&painter, rect.left(), cy, label);
        let track = Rect::from_min_size(
            Pos2::new(rect.left() + LABEL_W * s, cy - TRACK_H * 0.5 * s),
            Vec2::new(SLIDER_W * s, TRACK_H * s),
        );
        let hit = Rect::from_min_size(Pos2::new(track.left(), rect.top()), Vec2::new(track.width(), ROW_H * s));
        let id = self.next_id("slider_f");
        let resp = self.ui.interact(hit, id, Sense::click_and_drag());
        let (lo, hi) = (min, max);
        let t_of = |v: f64| -> f64 {
            let v = v.clamp(lo, hi);
            if log && lo > 0.0 && hi > lo {
                (v.ln() - lo.ln()) / (hi.ln() - lo.ln())
            } else {
                ((v - lo) / (hi - lo).max(1e-12)).clamp(0.0, 1.0)
            }
        };
        let v_of = |t: f64| -> f64 {
            let raw = if log && lo > 0.0 && hi > lo { lo * (hi / lo).powf(t) } else { lo + (hi - lo) * t };
            let raw = if step > 0.0 { (raw / step).round() * step } else { raw };
            let f = 10f64.powi(decimals as i32);
            ((raw * f).round() / f).clamp(lo, hi)
        };
        let mut changed = false;
        if (resp.clicked() || resp.dragged()) && hi > lo {
            if let Some(p) = self.ui.ctx().pointer_interact_pos() {
                let t = ((p.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0) as f64;
                let nv = v_of(t);
                if (nv - *value).abs() > 1e-12 {
                    *value = nv;
                    changed = true;
                }
            }
        }
        paint_track(&painter, track, t_of(*value) as f32, s);
        if resp.hovered() || resp.dragged() {
            self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let box_rect = Rect::from_min_size(
            Pos2::new(track.right() + VALUE_GAP * s, rect.top()),
            Vec2::new(VALUE_W * s, ROW_H * s),
        );
        let mut v = *value;
        if self.drag_f64(box_rect, &mut v, lo, hi, decimals, suffix) && (v - *value).abs() > 1e-12 {
            *value = v;
            changed = true;
        }
        if changed {
            self.changed = true;
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    pub fn slider_f32(&mut self, label: &str, value: &mut f32, min: f32, max: f32, log: bool, decimals: usize, step: f32, suffix: &str) -> bool {
        let mut v = *value as f64;
        if self.slider_f64(label, &mut v, min as f64, max as f64, log, decimals, step as f64, suffix) {
            *value = v as f32;
            true
        } else {
            false
        }
    }

    fn drag_i32(&mut self, rect: Rect, v: &mut i32, range: RangeInclusive<i32>, suffix: &str) -> bool {
        let s = self.s;
        let mut changed = false;
        let suffix = suffix.to_owned();
        self.ui.scope_builder(
            egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().interact_size = Vec2::new(rect.width(), rect.height());
                ui.spacing_mut().button_padding = Vec2::new(2.0 * s, 0.0);
                ui.style_mut().explanation_tooltips = false;
                ui.style_mut().text_styles.insert(egui::TextStyle::Button, FontId::proportional(12.0));
                let mut dv = egui::DragValue::new(v).range(range);
                if !suffix.is_empty() {
                    dv = dv.suffix(suffix);
                }
                changed = ui.add_sized([rect.width(), rect.height()], dv).changed();
            },
        );
        changed
    }

    fn drag_f64(&mut self, rect: Rect, v: &mut f64, lo: f64, hi: f64, decimals: usize, suffix: &str) -> bool {
        let s = self.s;
        let mut changed = false;
        let suffix = suffix.to_owned();
        self.ui.scope_builder(
            egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().interact_size = Vec2::new(rect.width(), rect.height());
                ui.spacing_mut().button_padding = Vec2::new(2.0 * s, 0.0);
                ui.style_mut().explanation_tooltips = false;
                ui.style_mut().text_styles.insert(egui::TextStyle::Button, FontId::proportional(12.0));
                let mut dv = egui::DragValue::new(v).range(lo..=hi).fixed_decimals(decimals).speed(10f64.powi(-(decimals.min(3) as i32)) * 2.0);
                if !suffix.is_empty() {
                    dv = dv.suffix(suffix);
                }
                changed = ui.add_sized([rect.width(), rect.height()], dv).changed();
            },
        );
        changed
    }

    /// Пара числовых полей в одной строке (сдвиг X/Y).
    pub fn pair_f64(&mut self, label: &str, vals: &mut [f64; 2], prefix_a: &str, prefix_b: &str, lo: f64, hi: f64) -> bool {
        let s = self.s;
        let [a, b] = vals;
        let rect = self.alloc(ROW_H);
        self.ui.add_space((ROW_PITCH - ROW_H) * s);
        let painter = self.ui.painter().clone();
        self.draw_label(&painter, rect.left(), rect.center().y, label);
        let box_a = Rect::from_min_size(Pos2::new(rect.left() + LABEL_W * s, rect.top()), Vec2::new(VALUE_W * s, ROW_H * s));
        let box_b = Rect::from_min_size(Pos2::new(box_a.right() + 8.0 * s, rect.top()), Vec2::new(VALUE_W * s, ROW_H * s));
        let mut changed = false;
        for (rect_b, v, prefix) in [(box_a, a, prefix_a), (box_b, b, prefix_b)] {
            let mut ch = false;
            let prefix = prefix.to_owned();
            self.ui.scope_builder(
                egui::UiBuilder::new().max_rect(rect_b).layout(egui::Layout::left_to_right(egui::Align::Center)),
                |ui| {
                    ui.spacing_mut().interact_size = Vec2::new(rect_b.width(), rect_b.height());
                    ui.spacing_mut().button_padding = Vec2::new(2.0 * s, 0.0);
                    ui.style_mut().explanation_tooltips = false;
                    ui.style_mut().text_styles.insert(egui::TextStyle::Button, FontId::proportional(12.0));
                    let dv = egui::DragValue::new(v).range(lo..=hi).fixed_decimals(0).prefix(prefix);
                    ch = ui.add_sized([rect_b.width(), rect_b.height()], dv).changed();
                },
            );
            changed |= ch;
        }
        if changed {
            self.changed = true;
        }
        changed
    }

    /// Флажок 32×32 px с подписью справа.
    pub fn check(&mut self, label: &str, checked: &mut bool) -> bool {
        let s = self.s;
        let rect = self.alloc(CHECK);
        self.ui.add_space((ROW_PITCH - CHECK) * s);
        let painter = self.ui.painter().clone();
        let zbox = Rect::from_min_size(rect.min, Vec2::splat(CHECK * s));
        let font = fit_font(&painter, label, (CONTENT_W - CHECK - CHECK_GAP - 4.0) * s, 12.0, s);
        let g = painter.layout_no_wrap(label.to_owned(), font, INK);
        let label_x = zbox.right() + CHECK_GAP * s;
        let hit = Rect::from_min_max(zbox.min, Pos2::new((label_x + g.size().x + 8.0 * s).min(rect.right()), zbox.max.y));
        let id = self.next_id("check");
        let resp = self.ui.interact(hit, id, Sense::click());
        let mut changed = false;
        if resp.clicked() {
            *checked = !*checked;
            changed = true;
        }
        painter.rect_filled(zbox, 4.0 * s, TRACK);
        if *checked {
            let st = Stroke::new(2.0 * s, Color32::from_rgb(0x14, 0x14, 0x14));
            let p = |fx: f32, fy: f32| zbox.min + Vec2::new(fx * zbox.width(), fy * zbox.height());
            painter.add(egui::Shape::line(vec![p(0.20, 0.52), p(0.42, 0.74), p(0.80, 0.26)], st));
        }
        painter.rect_stroke(zbox, 4.0 * s, Stroke::new(1.0 * s, INK));
        painter.galley(Pos2::new(label_x, rect.center().y - g.size().y * 0.5), g, INK);
        if resp.hovered() {
            self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if changed {
            self.changed = true;
        }
        changed
    }

    /// Строка-переключатель: подпись слева, варианты-кнопками справа (с переносом на новые строки).
    pub fn radio<T: Copy + PartialEq>(&mut self, label: &str, value: &mut T, opts: &[(T, &str)]) -> bool {
        let s = self.s;
        let font = FontId::proportional(12.0);
        let pad_x = 12.0 * s;
        let gap = 6.0 * s;
        let area_w = VALUE_AREA_W * s;
        let widths: Vec<f32> = {
            let p = self.ui.painter();
            opts.iter().map(|(_, name)| (p.layout_no_wrap((*name).to_owned(), font.clone(), INK).size().x + pad_x * 2.0).min(area_w)).collect()
        };
        // Раскладка по строкам.
        let mut lines: Vec<Vec<(usize, f32, f32)>> = vec![Vec::new()];
        let mut cx = 0.0f32;
        for (i, w) in widths.iter().enumerate() {
            if cx > 0.0 && cx + *w > area_w + 0.01 {
                lines.push(Vec::new());
                cx = 0.0;
            }
            lines.last_mut().unwrap().push((i, cx, *w));
            cx += *w + gap;
        }
        let rect = self.alloc(lines.len() as f32 * ROW_PITCH);
        let painter = self.ui.painter().clone();
        self.draw_label(&painter, rect.left(), rect.top() + ROW_H * 0.5 * s, label);
        let mut changed = false;
        for (li, line) in lines.iter().enumerate() {
            for (i, x, w) in line {
                let r = Rect::from_min_size(
                    Pos2::new(rect.left() + LABEL_W * s + *x, rect.top() + li as f32 * ROW_PITCH * s + 2.0 * s),
                    Vec2::new(*w, (ROW_H - 4.0) * s),
                );
                let id = self.next_id("radio");
                let resp = self.ui.interact(r, id, Sense::click());
                let picked = *value == opts[*i].0;
                if resp.clicked() && !picked {
                    *value = opts[*i].0;
                    changed = true;
                }
                paint_button(&painter, r, opts[*i].1, picked, resp.hovered(), s);
                if resp.hovered() {
                    self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
            }
        }
        if changed {
            self.changed = true;
        }
        changed
    }

    /// Строка со списком: подпись слева, ComboBox справа во всю зону значений.
    pub fn combo(&mut self, label: &str, selected: &str, add: impl FnOnce(&mut Ui) -> bool) -> bool {
        let s = self.s;
        let rect = self.alloc(ROW_H);
        self.ui.add_space((ROW_PITCH - ROW_H) * s);
        let painter = self.ui.painter().clone();
        self.draw_label(&painter, rect.left(), rect.center().y, label);
        let area = Rect::from_min_size(
            Pos2::new(rect.left() + LABEL_W * s, rect.top()),
            Vec2::new(VALUE_AREA_W * s, ROW_H * s),
        );
        let id = self.next_id("combo");
        let mut changed = false;
        self.ui.scope_builder(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            ui.spacing_mut().interact_size = Vec2::new(area.width(), ROW_H * s);
            ui.spacing_mut().button_padding = Vec2::new(8.0 * s, 0.0);
            ui.style_mut().text_styles.insert(egui::TextStyle::Button, FontId::proportional(12.0));
            let r = egui::ComboBox::from_id_salt(id).width(area.width() - 4.0 * s).selected_text(selected).show_ui(ui, add);
            changed = r.inner.unwrap_or(false);
        });
        if changed {
            self.changed = true;
        }
        changed
    }

    /// Строка цвета: подпись слева, цветная кнопка 82×33 px.
    pub fn color(&mut self, label: &str, rgb: &mut [u8; 3]) -> bool {
        let s = self.s;
        let rect = self.alloc(ROW_H);
        self.ui.add_space((ROW_PITCH - ROW_H) * s);
        let painter = self.ui.painter().clone();
        self.draw_label(&painter, rect.left(), rect.center().y, label);
        let box_rect = Rect::from_min_size(Pos2::new(rect.left() + LABEL_W * s, rect.top()), Vec2::new(VALUE_W * s, ROW_H * s));
        let mut changed = false;
        self.ui.scope_builder(egui::UiBuilder::new().max_rect(box_rect).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            ui.spacing_mut().interact_size = Vec2::new(box_rect.width(), box_rect.height());
            ui.spacing_mut().button_padding = Vec2::new(2.0 * s, 0.0);
            let r = ui.color_edit_button_srgb(rgb);
            changed = r.changed();
        });
        if changed {
            self.changed = true;
        }
        changed
    }

    /// Образец цвета 82×33 px (только показ; `clicked` — щёлкнули) и подпись `tail` справа.
    pub fn swatch(&mut self, label: &str, rgb: [u8; 3], tail: &str) -> bool {
        let s = self.s;
        let rect = self.alloc(ROW_H);
        self.ui.add_space((ROW_PITCH - ROW_H) * s);
        let painter = self.ui.painter().clone();
        self.draw_label(&painter, rect.left(), rect.center().y, label);
        let box_rect = Rect::from_min_size(Pos2::new(rect.left() + LABEL_W * s, rect.top()), Vec2::new(VALUE_W * s, ROW_H * s));
        let id = self.next_id("swatch");
        let resp = self.ui.interact(box_rect, id, Sense::click());
        painter.rect_filled(box_rect, 4.0 * s, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
        painter.rect_stroke(box_rect, 4.0 * s, Stroke::new(1.0 * s, INK));
        if !tail.is_empty() {
            let font = FontId::proportional(12.0);
            painter.text(Pos2::new(box_rect.right() + 10.0 * s, rect.center().y), Align2::LEFT_CENTER, tail, font, INK);
        }
        if resp.hovered() && tail.is_empty() {
            self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        resp.clicked()
    }

    /// Редактор по центру панели (без подписи слева): зона значений 328 px по середине 419 px.
    pub fn custom_centered(&mut self, h_px: f32, add: impl FnOnce(&mut Ui, f32) -> bool) -> bool {
        let s = self.s;
        let rect = self.alloc(h_px);
        self.ui.add_space((ROW_PITCH - ROW_H) * s);
        let x0 = (CONTENT_W - VALUE_AREA_W) * 0.5;
        let area = Rect::from_min_size(Pos2::new(rect.left() + x0 * s, rect.top()), Vec2::new(VALUE_AREA_W * s, h_px * s));
        let mut changed = false;
        self.ui.scope_builder(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::top_down(egui::Align::Center)), |ui| {
            ui.set_max_width(area.width());
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 4.0 * s);
            changed = add(ui, s);
        });
        if changed {
            self.changed = true;
        }
        changed
    }

    /// Произвольный редактор в зоне значений (кривая и т.п.): подпись слева, `h_px` высоты.
    pub fn custom(&mut self, label: &str, h_px: f32, add: impl FnOnce(&mut Ui, f32) -> bool) -> bool {
        let s = self.s;
        let rect = self.alloc(h_px);
        self.ui.add_space((ROW_PITCH - ROW_H) * s);
        let painter = self.ui.painter().clone();
        self.draw_label(&painter, rect.left(), rect.top() + ROW_H * 0.5 * s, label);
        let area = Rect::from_min_size(Pos2::new(rect.left() + LABEL_W * s, rect.top()), Vec2::new(VALUE_AREA_W * s, h_px * s));
        let mut changed = false;
        self.ui.scope_builder(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
            ui.set_max_width(area.width());
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 4.0 * s);
            changed = add(ui, s);
        });
        if changed {
            self.changed = true;
        }
        changed
    }

    /// Заголовок раздела (полужирный, как в полосе заголовка окна).
    pub fn header(&mut self, text: &str) {
        let s = self.s;
        let font = FontId::proportional(12.0);
        let g = self.ui.painter().layout_no_wrap(text.to_owned(), font, INK);
        let (rect, _) = self.ui.allocate_exact_size(Vec2::new(CONTENT_W * s, 22.0 * s), Sense::hover());
        let p = self.ui.painter().clone();
        p.galley(rect.min, g.clone(), INK);
        p.galley(rect.min + Vec2::new(0.5 * s, 0.0), g, INK);
        self.ui.add_space(3.0 * s);
    }

    /// Пояснение мелким шрифтом.
    pub fn note(&mut self, text: &str) {
        let s = self.s;
        let font = FontId::proportional(10.0);
        let g = self.ui.painter().layout(text.to_owned(), font, SOFT, CONTENT_W * s);
        let h = g.size().y + 6.0 * s;
        let (rect, _) = self.ui.allocate_exact_size(Vec2::new(CONTENT_W * s, h), Sense::hover());
        self.ui.painter().galley(rect.min, g, SOFT);
        self.ui.add_space(3.0 * s);
    }

    /// Нижний ряд: пол-строки пустого места, затем [Предпросмотр] [Сбросить] … [Подтвердить].
    pub fn footer(&mut self, preview: Option<&mut bool>, reset: bool, confirm: bool, busy: bool) -> Footer {
        let s = self.s;
        self.ui.add_space(BOTTOM_GAP * s);
        let rect = self.alloc(ROW_H);
        let painter = self.ui.painter().clone();
        let mut out = Footer { reset: false, confirm: false };
        let mut reset_x = if preview.is_some() { RESET_X } else { 0.0 };
        if let Some(p) = preview {
            let zbox = Rect::from_min_size(rect.min, Vec2::splat(CHECK * s));
            let label = tr("Предпросмотр");
            let font = fit_font(&painter, label, 140.0 * s, 12.0, s);
            let g = painter.layout_no_wrap(label.to_owned(), font, INK);
            let label_x = zbox.right() + CHECK_GAP * s;
            let hit = Rect::from_min_max(zbox.min, Pos2::new(label_x + g.size().x + 8.0 * s, zbox.max.y));
            let id = self.next_id("prev");
            let resp = self.ui.interact(hit, id, Sense::click());
            if resp.clicked() {
                *p = !*p;
                self.changed = true;
            }
            painter.rect_filled(zbox, 4.0 * s, TRACK);
            if *p {
                let st = Stroke::new(2.0 * s, Color32::from_rgb(0x14, 0x14, 0x14));
                let q = |fx: f32, fy: f32| zbox.min + Vec2::new(fx * zbox.width(), fy * zbox.height());
                painter.add(egui::Shape::line(vec![q(0.20, 0.52), q(0.42, 0.74), q(0.80, 0.26)], st));
            }
            painter.rect_stroke(zbox, 4.0 * s, Stroke::new(1.0 * s, INK));
            let text_right = label_x + g.size().x + 8.0 * s;
            painter.galley(Pos2::new(label_x, rect.center().y - g.size().y * 0.5), g, INK);
            if resp.hovered() {
                self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            // Кнопка «Сбросить» не наезжает на длинную подпись (в русском «Предпросмотр»).
            reset_x = reset_x.max(text_right / s);
        }
        if reset {
            let r = Rect::from_min_size(Pos2::new(rect.left() + reset_x * s, rect.top()), Vec2::new(RESET_W * s, ROW_H * s));
            let id = self.next_id("reset");
            let resp = self.ui.interact(r, id, Sense::click());
            paint_button(&painter, r, tr("Сбросить"), false, resp.hovered(), s);
            if resp.hovered() {
                self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                out.reset = true;
            }
            if busy {
                let sp = Rect::from_center_size(Pos2::new(r.right() + 20.0 * s, r.center().y), Vec2::splat(20.0 * s));
                self.ui.put(sp, egui::Spinner::new().size(18.0 * s).color(INK));
            }
        }
        if confirm {
            let r = Rect::from_min_size(
                Pos2::new(rect.left() + (CONTENT_W - OK_W) * s, rect.top()),
                Vec2::new(OK_W * s, ROW_H * s),
            );
            let id = self.next_id("ok");
            let resp = self.ui.interact(r, id, Sense::click());
            paint_button(&painter, r, tr("Подтвердить"), true, resp.hovered(), s);
            if resp.hovered() {
                self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                out.confirm = true;
            }
        }
        out
    }
}