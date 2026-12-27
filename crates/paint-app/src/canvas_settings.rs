//! Окно «Настройки холста»: бумага выбранного слоя (текстура, масштаб, поворот, режим текстуры,
//! режим цвета SAI / «小p» с кривой силы, «применить к перу»). Параметры бумаги вынесены сюда из
//! раздела «Спецэффект» правой панели; кнопка входа — значок ползунков во втором ряду панели слоёв.

use crate::i18n::tr;
use crate::PaintApp;
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};
use paint_core::paper::{Paper, PaperColorMode, PaperTexture, TexColorMode};

const COLS: usize = 5;
const GAP: f32 = 6.0;

impl PaintApp {
    pub(crate) fn canvas_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_canvas_settings {
            return;
        }
        let mut open = true;
        crate::sai_ui::dialog(tr("Настройки холста"))
            .id(egui::Id::new("canvas_settings"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_width(300.0)
            .max_width(300.0)
            .default_width(300.0)
            .show(ctx, |ui| self.canvas_settings_body(ui));
        if !open {
            self.show_canvas_settings = false;
        }
    }

    fn canvas_settings_body(&mut self, ui: &mut egui::Ui) {
        if self.paper_names.is_none() {
            self.paper_names = Some(paint_core::paper::names());
        }
        let names = self.paper_names.clone().unwrap_or_default();
        let path = self.selected.clone();
        // Старые файлы с послойной «小p» переводим в холстовую текстуру (один раз).
        self.doc.promote_legacy_canvas_paper();
        let Some(layer) = self.doc.layer(&path) else {
            return;
        };
        let layer_paper = layer.paper.clone();
        // «小p» — глобальная холстовая текстура (`doc.canvas_paper`), SAI — бумага слоя.
        let from_doc = layer_paper.is_none() && self.doc.canvas_paper.is_some();
        let existing = layer_paper.clone().or_else(|| self.doc.canvas_paper.clone());
        let current_name = existing.as_ref().map(|p| p.name.clone());
        let mut has = existing.is_some();
        let mut p = existing.clone().unwrap_or_else(|| Paper::new("", 15, 100, 0));
        let mut changed = false;
        let before_active = self.doc.canvas_paper_active();

        // Тело окна не должно перетаскивать само окно: фоновый drag-приёмник перехватывает
        // протяжку, начатую на кнопках/полях с Sense::click (иначе клик по «−/+» с дрожью
        // руки сдвигает окно и панель «трясётся»). Перемещение остаётся за полосой заголовка.
        // Прямоугольник берём по прошлому кадру: max_rect окна с авторазмером может быть
        // выше фактического тела (запоминает максимальную высоту), и при возврате из «小p»
        // в SAI невидимый приёмник выступал бы под окном.
        const BLOCK_ID: &str = "canvas_settings_body_drag_block";
        let block_rect = ui
            .data(|d| d.get_temp::<Rect>(egui::Id::new((BLOCK_ID, "rect"))))
            .unwrap_or_else(|| ui.available_rect_before_wrap());
        let _ = ui.interact(block_rect, egui::Id::new(BLOCK_ID), Sense::click_and_drag());

        ui.add_space(2.0);
        // 顶部开关「画布」：保留当前纹理与参数，只关闭/开启画布纹理本身。
        let mut canvas_on = has && p.enabled;
        ui.add_enabled_ui(has, |ui| {
            if ui.checkbox(&mut canvas_on, tr("Холст")).changed() && has && canvas_on != p.enabled {
                p.enabled = canvas_on;
                changed = true;
            }
        });
        ui.add_space(4.0);
        // Сетка миниатюр: 5 столбцов, две строки видны сразу, остальное — прокруткой.
        let avail = (ui.available_width() - 2.0).max(120.0);
        let tile = ((avail - GAP * (COLS as f32 - 1.0)) / COLS as f32).floor().clamp(24.0, 72.0);
        let mut pick: Option<Option<String>> = None;
        egui::ScrollArea::vertical()
            .id_salt("canvas_settings_tex_scroll")
            .max_height(tile * 2.0 + GAP)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if names.is_empty() {
                    ui.label(egui::RichText::new("[ Нет ]").color(crate::sai_ui::dim()));
                    return;
                }
                ui.spacing_mut().item_spacing = Vec2::new(GAP, GAP);
                egui::Grid::new("canvas_settings_tex_grid")
                    .num_columns(COLS)
                    .spacing([GAP, GAP])
                    .show(ui, |ui| {
                        for (i, name) in names.iter().enumerate() {
                            if i > 0 && i % COLS == 0 {
                                ui.end_row();
                            }
                            let selected = current_name.as_deref() == Some(name.as_str());
                            if let Some(act) = self.paper_thumb_tile(ui, name, tile, selected, has) {
                                pick = Some(act);
                            }
                        }
                    });
            });
        // Отступ между сеткой текстур и строками параметров.
        ui.add_space(8.0);
        if let Some(act) = pick {
            match act {
                Some(name) => {
                    if existing.is_none() || current_name.as_deref() != Some(name.as_str()) {
                        let (strength, scale, flag) = if has { (p.strength, p.scale, p.flag) } else { (15, 100, 0) };
                        let mut np = Paper::new(&name, strength, scale, flag);
                        if has {
                            np.rotation = p.rotation;
                            np.tex_color = p.tex_color;
                            np.color_mode = p.color_mode;
                            np.curve = p.curve.clone();
                        }
                        p = np;
                        has = true;
                        changed = true;
                    }
                }
                None => {
                    if has {
                        has = false;
                        changed = true;
                    }
                }
            }
        }

        // Если текстура не найдена — предупреждение, как в прежней панели бумаги.
        if has && p.texture.is_none() {
            let warn = crate::i18n::trf("Файл «{0}.bmp» не найден", &[&p.name]);
            ui.label(egui::RichText::new(warn).color(Color32::from_rgb(190, 70, 50)).small());
        }

        let labels = [
            tr("МасштабБумаги"),
            tr("Поворот"),
            tr("Режим текстуры"),
            tr("Режим цвета"),
            tr("Сила"),
            tr("Кривая силы"),
        ];
        let lw = crate::sai_ui::label_w(ui, 58.0, &labels);
        let ctrl_w = (avail - lw).max(60.0);

        // Масштаб: 10…500 %. Поле «− [значение] +»: перетаскивание по числу меняет значение
        // шагами (без привязки к позиции курсора), кнопки −/+ — по одному шагу.
        let mut scale_v = p.scale as f32;
        let mut scale_changed = false;
        crate::sai_ui::row(ui, tr("МасштабБумаги"), lw, has, |ui| {
            let w = ui.available_width();
            let v = &mut scale_v;
            let text = format!("{:.0}%", v.round());
            if crate::sai_ui::size_stepper(ui, v, 10.0, 500.0, 1.0, text, w).changed() {
                scale_changed = true;
            }
        });
        if scale_changed {
            let ns = scale_v.round().clamp(10.0, 500.0) as u16;
            if ns != p.scale {
                p.scale = ns;
                changed = true;
            }
        }

        // Поворот вокруг центра холста: −180…180°, положительный — по часовой стрелке.
        let mut rot_v = p.rotation.round().clamp(-180.0, 180.0);
        let mut rot_changed = false;
        crate::sai_ui::row(ui, tr("Поворот"), lw, has, |ui| {
            let w = ui.available_width();
            let v = &mut rot_v;
            let text = format!("{:.0}°", v.round());
            if crate::sai_ui::size_stepper(ui, v, -180.0, 180.0, 1.0, text, w).changed() {
                rot_changed = true;
            }
        });
        if rot_changed {
            let nr = rot_v.round().clamp(-180.0, 180.0);
            if (nr - p.rotation).abs() > 1e-4 {
                p.rotation = nr;
                changed = true;
            }
        }

        // Режим текстуры: серая (как SAI) или исходные цвета файла.
        let mut tex_mode = p.tex_color;
        let seg_w = ((ctrl_w - 4.0) / 2.0).max(36.0);
        crate::sai_ui::row(ui, tr("Режим текстуры"), lw, has, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if crate::sai_ui::tab_button(ui, tr("Монохромная"), tex_mode == TexColorMode::Mono, seg_w).clicked() {
                tex_mode = TexColorMode::Mono;
            }
            if crate::sai_ui::tab_button(ui, tr("Исходные цвета"), tex_mode == TexColorMode::Original, seg_w).clicked() {
                tex_mode = TexColorMode::Original;
            }
        });
        if tex_mode != p.tex_color {
            p.tex_color = tex_mode;
            changed = true;
        }

        // Режим цвета: прежний SAI (по альфе) или «小p» (линейный затемнитель + кривая силы).
        let mut color_mode = p.color_mode;
        crate::sai_ui::row(ui, tr("Режим цвета"), lw, has, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if crate::sai_ui::tab_button(ui, "sai", color_mode == PaperColorMode::Sai, seg_w).clicked() {
                color_mode = PaperColorMode::Sai;
            }
            if crate::sai_ui::tab_button(ui, "小p", color_mode == PaperColorMode::XiaoP, seg_w).clicked() {
                color_mode = PaperColorMode::XiaoP;
            }
        });
        if color_mode != p.color_mode {
            p.color_mode = color_mode;
            changed = true;
        }

        if p.color_mode == PaperColorMode::Sai {
            // Сила SAI 0…100 %.
            let mut str_v = p.strength as f32;
            let mut str_changed = false;
            crate::sai_ui::row(ui, tr("Сила"), lw, has, |ui| {
                let w = (ui.available_width() - 2.0).max(36.0);
                let v = &mut str_v;
                if crate::sai_ui::bar(ui, v, 0.0, 100.0, format!("{:.0}", v.round()), w, has).changed() {
                    *v = v.round().clamp(0.0, 100.0);
                    str_changed = true;
                }
            });
            if str_changed {
                let ns = str_v.round().clamp(0.0, 100.0) as u16;
                if ns != p.strength {
                    p.strength = ns;
                    changed = true;
                }
            }
        } else {
            // «小p»: кривые силы как у слоя коррекции «Кривые» — вкладки RGB / R / G / B,
            // квадратный график, но ровно 4 узла на кривую (без добавления/удаления щелчком).
            crate::sai_ui::row(ui, tr("Кривая силы"), lw, has, |_ui| {});
            let mut curves = paint_core::paper::sanitize_curves(&p.curve);
            let mut curve_changed = false;
            let side = (avail - 12.0).max(120.0);
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    crate::layer_style::curves_editor_fixed4(ui, &mut curves, &mut curve_changed, has, side);
                });
            });
            if curve_changed && has {
                p.curve = paint_core::paper::sanitize_curves(&curves);
                changed = true;
            }
            ui.add_space(2.0);
            let mut reset = false;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add_space(lw);
                ui.add_enabled_ui(has, |ui| {
                    if ui.add(egui::Button::new(tr("Сброс")).min_size(Vec2::new(64.0, crate::sai_ui::CTRL_H))).clicked() {
                        reset = true;
                    }
                });
            });
            if reset && !paint_core::paper::is_identity_curves(&p.curve) {
                p.curve = paint_core::paper::default_curve();
                changed = true;
            }
        }

        // «Применить к перу».
        let mut flag = p.flag != 0;
        crate::sai_ui::check_enabled(ui, has, &mut flag, tr("Применить к перу"));
        if flag != (p.flag != 0) {
            p.flag = if flag { 1 } else { 0 };
            changed = true;
        }

        // Запоминаем фактическое тело (с полями рамки окна 12×10) для drag-приёмника
        // следующего кадра — он не даёт протяжкой внутри панели сдвинуть окно.
        let used = ui.min_rect();
        let body_rect = Rect::from_min_max(
            used.min - Vec2::new(12.0, 12.0),
            used.max + Vec2::new(16.0, 10.0),
        );
        ui.data_mut(|d| d.insert_temp(egui::Id::new((BLOCK_ID, "rect")), body_rect));

        if changed {
            let final_xiaop = has && p.color_mode == PaperColorMode::XiaoP;
            let mut doc_touched = false;
            let mut layer_touched = false;
            if final_xiaop {
                // «小p» — одна холстовая текстура на весь документ, у слоёв её больше нет.
                self.doc.canvas_paper = Some(p);
                doc_touched = true;
                if let Some(l) = self.doc.layer_mut(&path) {
                    if l.paper.take().is_some() {
                        layer_touched = true;
                    }
                }
            } else if from_doc {
                // Переключили глобальную «小p» обратно на SAI: возвращаем бумагу выбранному слою.
                self.doc.canvas_paper = None;
                doc_touched = true;
                if let Some(l) = self.doc.layer_mut(&path) {
                    l.paper = if has { Some(p) } else { None };
                }
                layer_touched = has;
            } else if let Some(l) = self.doc.layer_mut(&path) {
                l.paper = if has { Some(p) } else { None };
                layer_touched = true;
            }
            let after_active = self.doc.canvas_paper_active();
            if layer_touched && doc_touched {
                // Изменились и слои, и холстовая текстура — пересобрать всё.
                self.canvas_paper_structure_changed();
            } else if doc_touched {
                if before_active && after_active {
                    // Только параметры «小p»: базовые плитки слоёв не пересчитываем,
                    // экранные пересобираем параллельно из кэша — без волны по плиткам.
                    self.refresh_canvas_paper_display();
                } else {
                    self.canvas_paper_structure_changed();
                }
            } else if layer_touched {
                self.pending_layer_refresh.push(path);
                self.dirty = true;
            }
            self.dirty = true;
        }
    }

    /// Одна клетка сетки текстур: миниатюра, рамка выбранной, крестик «убрать» при наведении,
    /// правый клик — убрать бумагу. Возвращает выбранное действие: `Some(name)` или `None` (убрать).
    fn paper_thumb_tile(
        &mut self,
        ui: &mut egui::Ui,
        name: &str,
        tile: f32,
        selected: bool,
        has_paper: bool,
    ) -> Option<Option<String>> {
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(tile), Sense::click());
        let painter = ui.painter_at(rect);
        let bg = Color32::from_rgb(250, 250, 250);
        painter.rect_filled(rect, 4.0, bg);
        let handle = self.paper_thumb(ui.ctx(), name);
        match handle {
            Some(tex) => {
                let inner = rect.shrink(2.5);
                painter.image(
                    tex.id(),
                    inner,
                    Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "?",
                    egui::FontId::proportional(18.0),
                    crate::sai_ui::dim(),
                );
            }
        }
        let edge = if selected {
            Stroke::new(2.0_f32, Color32::from_rgb(45, 125, 235))
        } else if resp.hovered() {
            Stroke::new(1.5_f32, Color32::from_rgb(140, 160, 200))
        } else {
            Stroke::new(1.0_f32, Color32::from_gray(190))
        };
        painter.rect_stroke(rect.shrink(0.5), 4.0, edge);

        // Крестик «убрать бумагу» на выбранной клетке при наведении.
        let mut badge = Rect::NOTHING;
        if selected && has_paper && resp.hovered() {
            let c = Pos2::new(rect.right() - 9.0, rect.top() + 9.0);
            badge = Rect::from_center_size(c, Vec2::splat(16.0));
            painter.circle_filled(c, 8.0, Color32::from_rgba_unmultiplied(30, 34, 42, 220));
            painter.line_segment([c + Vec2::new(-3.5, -3.5), c + Vec2::new(3.5, 3.5)], Stroke::new(1.6_f32, Color32::WHITE));
            painter.line_segment([c + Vec2::new(3.5, -3.5), c + Vec2::new(-3.5, 3.5)], Stroke::new(1.6_f32, Color32::WHITE));
        }

        let ptr = ui.input(|i| i.pointer.interact_pos());
        let on_badge = ptr.is_some_and(|q| badge.contains(q));
        if resp.secondary_clicked() && has_paper {
            return Some(None);
        }
        if resp.clicked() {
            if on_badge {
                return Some(None);
            }
            return Some(Some(name.to_string()));
        }
        let resp = resp.on_hover_text_at_pointer(format!("{name}\n{}", tr("Убрать бумагу")));
        let _ = resp;
        None
    }

    fn paper_thumb(&mut self, ctx: &egui::Context, name: &str) -> Option<egui::TextureHandle> {
        if let Some(t) = self.paper_thumbs.get(name) {
            return Some(t.clone());
        }
        let tex = paint_core::paper::texture(name)?;
        let img = paper_thumbnail(&tex, 64);
        let handle = ctx.load_texture(
            format!("canvas_settings_paper_{name}"),
            img,
            egui::TextureOptions::LINEAR,
        );
        self.paper_thumbs.insert(name.to_string(), handle.clone());
        Some(handle)
    }
}

/// Миниатюра текстуры бумаги для сетки. Уменьшение — усреднением блоков (а не выборкой
/// отдельных точек), иначе мелкий рисунок на плитке превращается в шум. Серые текстуры
/// слегка растягиваются по контрасту, чтобы рисунок читался; цветные — в исходных цветах.
fn paper_thumbnail(tex: &PaperTexture, n: usize) -> egui::ColorImage {
    let n = n.max(8);
    let mut px = vec![255u8; n * n * 4];
    let (tw, th) = (tex.width, tex.height);
    if tw == 0 || th == 0 {
        return egui::ColorImage::from_rgba_unmultiplied([n, n], &px);
    }
    let cell = |k: usize, total: usize, src: usize| -> (usize, usize) {
        let a = (k * src / total).min(src - 1);
        let b = (((k + 1) * src + total - 1) / total).clamp(a + 1, src);
        (a, b)
    };
    let mut rgb_cells: Vec<[f32; 3]> = Vec::with_capacity(n * n);
    let mut gray_cells: Vec<f32> = Vec::with_capacity(n * n);
    for y in 0..n {
        let (sy0, sy1) = cell(y, n, th);
        for x in 0..n {
            let (sx0, sx1) = cell(x, n, tw);
            let mut sum = [0.0f32; 3];
            let mut cnt = 0u32;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let i = sy * tw + sx;
                    let c = if let Some(rgb) = tex.rgb.as_ref() {
                        rgb.get(i).copied().unwrap_or([255, 255, 255])
                    } else {
                        let g0 = tex.gray.get(i).copied().unwrap_or(255);
                        [g0, g0, g0]
                    };
                    sum[0] += c[0] as f32;
                    sum[1] += c[1] as f32;
                    sum[2] += c[2] as f32;
                    cnt += 1;
                }
            }
            let inv = 1.0 / cnt.max(1) as f32;
            if tex.rgb.is_some() {
                rgb_cells.push([sum[0] * inv, sum[1] * inv, sum[2] * inv]);
            } else {
                gray_cells.push(sum[0] * inv);
            }
        }
    }
    if tex.rgb.is_some() {
        for (k, c) in rgb_cells.iter().enumerate() {
            let o = k * 4;
            px[o] = c[0].round().clamp(0.0, 255.0) as u8;
            px[o + 1] = c[1].round().clamp(0.0, 255.0) as u8;
            px[o + 2] = c[2].round().clamp(0.0, 255.0) as u8;
            px[o + 3] = 255;
        }
    } else {
        let lo = gray_cells.iter().copied().fold(255.0f32, f32::min);
        let hi = gray_cells.iter().copied().fold(0.0f32, f32::max);
        let span = (hi - lo).max(1.0);
        for (k, v) in gray_cells.iter().enumerate() {
            let g = if hi - lo < 6.0 {
                128.0
            } else {
                32.0 + ((v - lo) / span).clamp(0.0, 1.0) * 200.0
            };
            let o = k * 4;
            let gu = g.round().clamp(0.0, 255.0) as u8;
            px[o] = gu;
            px[o + 1] = gu;
            px[o + 2] = gu;
            px[o + 3] = 255;
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([n, n], &px)
}

