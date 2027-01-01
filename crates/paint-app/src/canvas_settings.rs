//! Окно «Настройки холста»: слева — список своих пресетов холста (плюс встроенный
//! «Пустой холст», то есть выключенная текстура), справа — бумага выбранного слоя
//! (текстура, масштаб, поворот, режим текстуры, режим цвета SAI / «小p» с кривой силы,
//! «применить к перу»). Отдельного выключателя «Холст» больше нет: его роль играет
//! встроенный пресет «Пустой холст». Пресеты сохраняются, переименовываются, удаляются,
//! импортируются и выгружаются файлами `.gscanvas` (см. `canvas_presets`).

use crate::canvas_presets;
use crate::i18n::{tr, trf};
use crate::PaintApp;
use eframe::egui::{self, Align, Color32, FontId, Layout, Pos2, Rect, Sense, Stroke, Vec2};
use paint_core::curves::Curves;
use paint_core::paper::{Paper, PaperColorMode, PaperTexture, TexColorMode};

const COLS: usize = 5;
const GAP: f32 = 6.0;
/// Ширина окна: фиксированная, как у старых настроек холста.
const WIN_W: f32 = 450.0;
/// Колонка пресетов и зазор до разделителя/правой колонки — как в «Параметрах кисти».
const LEFT_W: f32 = 104.0;
const SIDEBAR_GAP: f32 = 12.0;
/// Высота тела по умолчанию (дальше меняется только перетаскиванием нижней полоски).
const BODY_H_DEFAULT: f32 = 380.0;
const TOOLBAR_H: f32 = 24.0;
const ROW_H: f32 = 24.0;

enum PresetPick {
    Blank,
    User(String),
}

struct RowAction {
    clicked: bool,
    double: bool,
    delete: bool,
}

fn same_curves(a: &Curves, b: &Curves) -> bool {
    let ch = |x: &[paint_core::curves::CurvePoint], y: &[paint_core::curves::CurvePoint]| {
        let (x, y) = (paint_core::paper::sanitize_curve(x), paint_core::paper::sanitize_curve(y));
        x.len() == y.len()
            && x.iter()
                .zip(&y)
                .all(|(p, q)| (p.input - q.input).abs() < 1e-4 && (p.output - q.output).abs() < 1e-4)
    };
    ch(&a.master, &b.master)
        && (0..3).all(|i| ch(&a.per_channel[i], &b.per_channel[i]))
}

fn same_canvas_settings(a: &Paper, b: &Paper) -> bool {
    a.name == b.name
        && a.strength == b.strength
        && a.scale == b.scale
        && a.flag == b.flag
        && (a.rotation - b.rotation).abs() < 1e-4
        && a.tex_color == b.tex_color
        && a.color_mode == b.color_mode
        && same_curves(&a.curve, &b.curve)
}

impl PaintApp {
    pub(crate) fn canvas_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_canvas_settings {
            return;
        }
        let mut open = true;
        // Оформление как у окна «Параметры кисти»: только тёмная полоса заголовка,
        // без внешней рамки вокруг тела; высота — ровно по содержимому + нижняя полоска тяги.
        let body_font = ctx.style().text_styles.get(&egui::TextStyle::Body).cloned().unwrap_or_else(|| FontId::proportional(12.0));
        let half_text = ctx.fonts(|f| f.row_height(&body_font)) * 0.5;
        let half_char = ctx.fonts(|f| f.glyph_width(&body_font, '中')) * 0.5;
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
        let list_cap = (space.y - 190.0).max(200.0);
        let h_id = egui::Id::new("canvas_settings_body_h");
        let h = ctx
            .data(|d| d.get_temp::<f32>(h_id))
            .unwrap_or(BODY_H_DEFAULT)
            .clamp(160.0, list_cap);
        let body_h = h + 14.0 + half_text + half_char;
        crate::sai_ui::dialog(tr("Настройки холста"))
            .id(egui::Id::new("canvas_settings"))
            .open(&mut open)
            .collapsible(false)
            .top_frame()
            .padding(egui::Margin { left: half_char, right: half_char, top: half_text, bottom: half_char })
            .resizable(false)
            .min_width(WIN_W)
            .max_width(WIN_W)
            .default_width(WIN_W)
            .default_height(body_h + crate::sai_ui::dialog_title_h(ppp))
            .show(ctx, |ui| self.canvas_settings_body(ui, h, list_cap));
        if !open {
            self.show_canvas_settings = false;
            self.paper_preset_ask_new = None;
            self.paper_preset_rename = None;
            return;
        }
        self.canvas_preset_name_windows(ctx);
    }

    /// Открыть окно из кнопки панели: перечитать пресеты и выбрать совпадающий с холстом.
    pub(crate) fn open_canvas_settings(&mut self) {
        self.paper_presets.reload();
        self.sync_canvas_preset_selection();
        self.show_canvas_settings = true;
    }

    /// Текущая активная бумага холста (если текстура включена).
    fn current_canvas_paper(&mut self) -> Option<Paper> {
        self.doc.promote_legacy_canvas_paper();
        let path = self.selected.clone();
        let layer_paper = self.doc.layer(&path).and_then(|l| l.paper.clone());
        layer_paper
            .filter(|p| p.enabled && !p.name.is_empty())
            .or_else(|| self.doc.canvas_paper.clone().filter(|p| p.enabled && !p.name.is_empty()))
    }

    fn sync_canvas_preset_selection(&mut self) {
        self.paper_preset_sel = self.current_canvas_paper().and_then(|p| {
            self.paper_presets
                .items
                .iter()
                .find(|it| same_canvas_settings(&it.paper, &p))
                .map(|it| it.id.clone())
        });
    }

    /// Убрать текстуру холста («Пустой холст») у выбранного слоя и документа.
    pub(crate) fn clear_canvas_paper(&mut self) {
        let path = self.selected.clone();
        if self.doc.layer(&path).is_none() {
            return;
        }
        let before_active = self.doc.canvas_paper_active();
        let doc_touched = self.doc.canvas_paper.take().is_some();
        let mut layer_touched = false;
        if let Some(l) = self.doc.layer_mut(&path) {
            if l.paper.take().is_some() {
                layer_touched = true;
            }
        }
        if !doc_touched && !layer_touched {
            return;
        }
        if doc_touched {
            let after_active = self.doc.canvas_paper_active();
            if before_active && after_active {
                self.refresh_canvas_paper_display();
            } else {
                self.canvas_paper_structure_changed();
            }
        } else if layer_touched {
            self.pending_layer_refresh.push(path);
        }
        self.dirty = true;
    }

    /// Кнопка выбора холста в подвале панели слоёв: показывает имя текущего пресета холста
    /// («水彩», «Пустой холст»…) и по щелчку открывает список пресетов. Возвращает `true`,
    /// если холст в этом кадре сменили.
    pub(crate) fn canvas_footer_picker(&mut self, ui: &mut egui::Ui, width: f32) -> bool {
        let cur_paper = self
            .doc
            .layer(&self.selected)
            .and_then(|l| l.paper.as_ref())
            .filter(|p| p.enabled && !p.name.is_empty())
            .or_else(|| self.doc.canvas_paper.as_ref().filter(|p| p.enabled && !p.name.is_empty()))
            .cloned();
        let cur_id = cur_paper
            .as_ref()
            .and_then(|p| self.paper_presets.items.iter().find(|it| same_canvas_settings(&it.paper, p)).map(|it| it.id.clone()));
        let label = cur_id
            .as_ref()
            .and_then(|id| self.paper_presets.get(id))
            .map(|p| p.name.clone())
            .or_else(|| cur_paper.as_ref().map(|p| p.name.clone()))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| tr("Пустой холст").to_string());

        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click());
        let p = ui.painter();
        let dp = ui.ctx().pixels_per_point().max(1.0);
        let stroke = (1.0 / dp).max(0.75);
        let bg = if resp.hovered() { crate::sai_ui::gray(247) } else { Color32::WHITE };
        p.rect_filled(rect, 4.0, bg);
        p.rect_stroke(rect.shrink(0.5), 4.0, Stroke::new(stroke, crate::sai_ui::gray(110)));
        crate::sai_ui::fit_text(
            p,
            Pos2::new(rect.left() + 7.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            &label,
            (rect.width() - 12.0 - 16.0).max(16.0),
            12.5,
            crate::sai_ui::ink(),
        );
        let tc = Pos2::new(rect.right() - 10.5, rect.center().y);
        p.add(egui::Shape::convex_polygon(
            vec![tc + Vec2::new(-4.2, -2.4), tc + Vec2::new(4.2, -2.4), tc + Vec2::new(0.0, 3.2)],
            crate::sai_ui::ink(),
            Stroke::NONE,
        ));
        let resp = resp.on_hover_text(tr("Выбор холста"));
        let popup = ui.make_persistent_id("canvas_picker_popup");
        if resp.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        let mut pick: Option<Option<String>> = None;
        let mut open_settings = false;
        // Список раскрывается вверх: кнопка в подвале панели, вниз меню ушло бы за край.
        crate::sai_ui::styled_popup(ui, popup, &resp, true, 0.0, |ui| {
            egui::ScrollArea::vertical().max_height(320.0).auto_shrink([true, true]).show(ui, |ui| {
                if ui.selectable_label(cur_id.is_none() && cur_paper.is_none(), tr("Пустой холст")).clicked() {
                    pick = Some(None);
                }
                for it in &self.paper_presets.items {
                    if ui.selectable_label(cur_id.as_deref() == Some(it.id.as_str()), it.name.as_str()).clicked() {
                        pick = Some(Some(it.id.clone()));
                    }
                }
            });
            ui.separator();
            if ui.selectable_label(self.show_canvas_settings, tr("Настройки холста")).clicked() {
                open_settings = true;
            }
        });
        if open_settings {
            ui.memory_mut(|m| m.close_popup());
            if self.show_canvas_settings {
                self.show_canvas_settings = false;
            } else {
                self.open_canvas_settings();
            }
            return false;
        }
        let Some(sel) = pick else { return false };
        match sel {
            None => {
                self.clear_canvas_paper();
                self.paper_preset_sel = None;
            }
            Some(id) => {
                let Some(paper) = self.paper_presets.get(&id).map(|it| it.paper.clone()) else { return false };
                self.apply_canvas_preset_to_doc(&paper);
                self.paper_preset_sel = Some(id);
            }
        }
        true
    }

    /// Записать пресет холста в документ (после импорта или из списка).
    pub(crate) fn apply_canvas_preset_to_doc(&mut self, preset_paper: &Paper) {
        let path = self.selected.clone();
        if self.doc.layer(&path).is_none() {
            return;
        }
        let layer_paper = self.doc.layer(&path).and_then(|l| l.paper.clone());
        let from_doc = layer_paper.is_none() && self.doc.canvas_paper.is_some();
        let before_active = self.doc.canvas_paper_active();
        let mut p = preset_paper.clone();
        p.enabled = true;
        if p.texture.is_none() {
            p.texture = paint_core::paper::texture(&p.name);
        }
        let xiaop = p.color_mode == PaperColorMode::XiaoP;
        let mut doc_touched = false;
        let mut layer_touched = false;
        if xiaop {
            self.doc.canvas_paper = Some(p);
            doc_touched = true;
            if let Some(l) = self.doc.layer_mut(&path) {
                if l.paper.take().is_some() {
                    layer_touched = true;
                }
            }
        } else if from_doc {
            self.doc.canvas_paper = None;
            doc_touched = true;
            if let Some(l) = self.doc.layer_mut(&path) {
                l.paper = Some(p);
                layer_touched = true;
            }
        } else if let Some(l) = self.doc.layer_mut(&path) {
            l.paper = Some(p);
            layer_touched = true;
        }
        let after_active = self.doc.canvas_paper_active();
        if layer_touched && doc_touched {
            self.canvas_paper_structure_changed();
        } else if doc_touched {
            if before_active && after_active {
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

    /// Взять файл пресета холста (`.gscanvas` или ZIP-архив) в свою папку.
    pub(crate) fn import_canvas_preset_file(&mut self, path: &std::path::Path) {
        match self.paper_presets.import_any(path) {
            Ok(ids) if !ids.is_empty() => {
                let last = ids.last().cloned();
                let name = last
                    .as_ref()
                    .and_then(|id| self.paper_presets.get(id))
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                if let Some(id) = last.clone() {
                    if let Some(p) = self.paper_presets.get(&id).map(|it| it.paper.clone()) {
                        self.apply_canvas_preset_to_doc(&p);
                        self.paper_preset_sel = Some(id);
                    }
                }
                if ids.len() == 1 {
                    self.status = trf("Пресет холста импортирован: {0}", &[&name]);
                } else {
                    self.status = trf("Импортировано пресетов холста: {0}", &[&ids.len().to_string()]);
                }
                if let Some(ctx) = self.ctx.clone() {
                    ctx.request_repaint();
                }
            }
            Ok(_) => {}
            Err(e) => self.status = trf("Не удалось открыть {0}: {1}", &[&path.display().to_string(), &e]),
        }
    }

    pub(crate) fn export_canvas_preset_to(&mut self, id: &str, path: std::path::PathBuf) {
        let path = crate::files::with_ext(path, canvas_presets::EXT);
        let Some(p) = self.paper_presets.get(id).cloned() else {
            self.status = tr("Пресет холста не найден").to_string();
            return;
        };
        match self.paper_presets.export(&p, &path) {
            Ok(()) => self.status = trf("Пресет холста выгружен: {0}", &[&path.display().to_string()]),
            Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&path.display().to_string(), &e]),
        }
    }

    pub(crate) fn export_canvas_presets_to(&mut self, path: std::path::PathBuf) {
        let path = crate::files::with_ext(path, "zip");
        match self.paper_presets.export_all(&path) {
            Ok(n) => {
                self.status = trf(
                    "Выгружено пресетов холста: {0} → {1}",
                    &[&n.to_string(), &path.display().to_string()],
                )
            }
            Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&path.display().to_string(), &e]),
        }
    }

    fn create_canvas_preset_from_current(&mut self, name: &str) {
        let Some(p) = self.current_canvas_paper() else {
            self.status = tr("Нет текстуры холста для сохранения пресета").to_string();
            return;
        };
        match self.paper_presets.create(name, &p) {
            Ok(id) => {
                self.paper_preset_sel = Some(id);
                self.status = trf("Пресет холста сохранён: {0}", &[&name]);
            }
            Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&name, &e]),
        }
    }

    /// Окна ввода имени: новый пресет холста и переименование.
    fn canvas_preset_name_windows(&mut self, ctx: &egui::Context) {
        if let Some(mut name) = self.paper_preset_ask_new.clone() {
            let mut ok = false;
            let mut cancel = false;
            let mut open = true;
            crate::sai_ui::dialog(tr("Новый пресет холста"))
                .id(egui::Id::new("canvas_preset_new_window"))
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
                self.create_canvas_preset_from_current(name.trim());
                self.paper_preset_ask_new = None;
            } else if cancel {
                self.paper_preset_ask_new = None;
            } else {
                self.paper_preset_ask_new = Some(name);
            }
        }
        if let Some((id, mut name)) = self.paper_preset_rename.clone() {
            let mut ok = false;
            let mut cancel = false;
            let mut open = true;
            crate::sai_ui::dialog(tr("Переименовать"))
                .id(egui::Id::new("canvas_preset_rename_window"))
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
                match self.paper_presets.rename(&id, name.trim()) {
                    Ok(()) => self.status = tr("Пресет холста переименован").to_string(),
                    Err(e) => self.status = trf("Не удалось переименовать пресет: {0}", &[&e]),
                }
                self.paper_preset_rename = None;
            } else if cancel {
                self.paper_preset_rename = None;
            } else {
                self.paper_preset_rename = Some((id, name));
            }
        }
    }

    fn canvas_settings_body(&mut self, ui: &mut egui::Ui, h: f32, list_cap: f32) {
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
        let raw_existing = layer_paper.clone().or_else(|| self.doc.canvas_paper.clone());
        // Старый выключенный флажок `enabled=false` показываем как «Пустой холст».
        let existing = raw_existing.filter(|p| p.enabled && !p.name.is_empty());
        let mut has = existing.is_some();
        let mut p = existing.clone().unwrap_or_else(|| Paper::new("", 15, 100, 0));
        let mut changed = false;
        let before_active = self.doc.canvas_paper_active();
        let mut sel = self.paper_preset_sel.clone();
        if let Some(id) = &sel {
            if self.paper_presets.get(id).is_none() {
                sel = None;
            }
        }

        // Вся раскладка — как в «Параметрах кисти»: плоские колонки прямо на фоне тела окна,
        // один тонкий разделитель, без вложенных рамок и «коробок в коробке».
        let divider_top = ui.cursor().top();
        let inner_w = ui.available_width().max(120.0);
        ui.set_min_width(inner_w);
        let full_w = ui.max_rect().width();
        let content_w = (full_w - LEFT_W - SIDEBAR_GAP).max(120.0);
        let mut divider_x = 0.0_f32;
        let preset_rows: Vec<(String, String)> = self
            .paper_presets
            .items
            .iter()
            .map(|it| (it.id.clone(), it.name.clone()))
            .collect();
        let user_sel = sel.as_ref().is_some_and(|id| self.paper_presets.get(id).is_some());
        let has_presets = !self.paper_presets.items.is_empty();

        let mut pick: Option<PresetPick> = None;
        let mut rename_req: Option<(String, String)> = None;
        let mut delete_req: Option<String> = None;
        let mut import_pressed = false;
        let mut new_pressed = false;
        let mut save_pressed = false;
        let mut export_pressed = false;

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;

            // Левая колонка: плоский список пресетов прямо на фоне окна (без рамки/подложки),
            // внизу — закреплённая полоска значков; разделитель рисуем позже одной линией.
            let side = ui.allocate_ui_with_layout(
                Vec2::new(LEFT_W, h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(LEFT_W);
                    ui.set_max_width(LEFT_W);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    let list_h = (h - TOOLBAR_H - 4.0).max(20.0);
                    let (list_rect, _) = ui.allocate_exact_size(Vec2::new(LEFT_W, list_h), Sense::hover());
                    let mut list_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(list_rect)
                            .layout(Layout::top_down(Align::Min)),
                    );
                    list_ui.set_clip_rect(list_rect.intersect(ui.clip_rect()));
                    list_ui.spacing_mut().item_spacing = Vec2::new(0.0, 3.0);
                    crate::sai_ui::solid_scroll_for(&mut list_ui);
                    egui::ScrollArea::vertical()
                        .id_salt("canvas_presets_scroll")
                        .drag_to_scroll(false)
                        .auto_shrink([false, false])
                        .show(&mut list_ui, |ui| {
                            let w = ui.available_width().max(40.0);
                            let blank_label = tr("Пустой холст");
                            let blank_sel = !has;
                            let out = canvas_preset_row(ui, &blank_label, blank_sel, w, false);
                            if out.delete {
                                // у встроенного пресета удаления нет
                            } else if out.clicked || out.double {
                                pick = Some(PresetPick::Blank);
                            }
                            for (id, name) in &preset_rows {
                                let selected = has && sel.as_deref() == Some(id.as_str());
                                let out = canvas_preset_row(ui, name, selected, w, true);
                                if out.delete {
                                    delete_req = Some(id.clone());
                                } else if out.double {
                                    pick = Some(PresetPick::User(id.clone()));
                                    rename_req = Some((id.to_string(), name.to_string()));
                                } else if out.clicked {
                                    pick = Some(PresetPick::User(id.clone()));
                                }
                            }
                        });
                    ui.add_space(4.0);
                    let (tb_rect, _) = ui.allocate_exact_size(Vec2::new(LEFT_W, TOOLBAR_H), Sense::hover());
                let mut tb_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(tb_rect)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                tb_ui.spacing_mut().item_spacing.x = 4.0;
                let b = Vec2::new(24.0, TOOLBAR_H);
                let import_tip = tr("Импорт пресета холста…");
                if crate::sai_ui::icon_button(&mut tb_ui, b, false, true, import_tip, |p, r, c| {
                    crate::sai_ui::glyph(p, r, c, "preset_import")
                })
                .clicked()
                {
                    import_pressed = true;
                }
                let new_tip = tr("Сохранить как новый пресет…");
                if crate::sai_ui::icon_button(&mut tb_ui, b, false, has, new_tip, |p, r, c| {
                    crate::sai_ui::glyph(p, r, c, "plus")
                })
                .clicked()
                {
                    new_pressed = true;
                }
                let save_tip = if user_sel { tr("Обновить пресет") } else { tr("Сохранить как новый пресет…") };
                if crate::sai_ui::icon_button(&mut tb_ui, b, false, has, save_tip, |p, r, c| {
                    crate::sai_ui::glyph(p, r, c, "save")
                })
                .clicked()
                {
                    save_pressed = true;
                }
                let export_ok = user_sel || has_presets;
                let export_tip = if user_sel {
                    tr("Экспорт пресета холста…")
                } else if has_presets {
                    tr("Экспорт всех пресетов холста в ZIP…")
                } else {
                    tr("Нет пресетов холста для экспорта")
                };
                if crate::sai_ui::icon_button(&mut tb_ui, b, false, export_ok, export_tip, |p, r, c| {
                    crate::sai_ui::glyph(p, r, c, "export")
                })
                .clicked()
                {
                    export_pressed = true;
                }
            },
            );
            let side_right = side.response.rect.right();
            divider_x = side_right + SIDEBAR_GAP * 0.5;
            ui.add_space(SIDEBAR_GAP);

            // Выбор пресета применяется сразу, до отрисовки правой колонки.
            if let Some(act) = pick {
                match act {
                    PresetPick::Blank => {
                        if has {
                            has = false;
                            changed = true;
                        }
                        sel = None;
                    }
                    PresetPick::User(id) => {
                        if let Some(item) = self.paper_presets.get(&id).cloned() {
                            let mut np = item.paper.clone();
                            np.enabled = true;
                            if np.texture.is_none() {
                                np.texture = paint_core::paper::texture(&np.name);
                            }
                            let differs = !has || !same_canvas_settings(&p, &np);
                            p = np;
                            has = true;
                            sel = Some(id);
                            if differs {
                                changed = true;
                            }
                        } else {
                            sel = None;
                        }
                    }
                }
            }
            if let Some(id) = delete_req.take() {
                let was_sel = sel.as_deref() == Some(id.as_str());
                match self.paper_presets.remove(&id) {
                    Ok(()) => {
                        self.status = tr("Пресет холста удалён").to_string();
                        if was_sel {
                            sel = None;
                        }
                    }
                    Err(e) => self.status = trf("Не удалось удалить пресет: {0}", &[&e]),
                }
            }

            // Правая колонка: плоские строки параметров, одна вертикальная прокрутка.
            ui.allocate_ui_with_layout(
                Vec2::new(content_w, h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_min_width(content_w);
                    ui.set_max_width(content_w);
                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                    crate::sai_ui::solid_scroll_for(ui);
                    egui::ScrollArea::vertical()
                        .id_salt("canvas_settings_right_scroll")
                        .drag_to_scroll(false)
                        .max_height(h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                        // Ширина строк считается от постоянной ширины колонки (с запасом под
                        // отдельную колонку прокрутки и поля), поэтому содержимое никогда не
                        // распирает окно и не заходит под полосу.
                        let avail = (content_w - 20.0).max(100.0);
                        // Сетка миниатюр: 5 столбцов; если не влезает — правая колонка прокручивается.
                        let grid_w = (avail - 8.0).max(80.0);
                        let tile = ((grid_w - GAP * (COLS as f32 - 1.0)) / COLS as f32).floor().clamp(24.0, 72.0);
                        let current_name = if has { Some(p.name.as_str()) } else { None };
                        let mut pick_tex: Option<Option<String>> = None;
                        if names.is_empty() {
                            ui.label(egui::RichText::new(tr("[ Нет ]")).color(crate::sai_ui::dim()));
                        } else {
                            ui.spacing_mut().item_spacing = Vec2::new(GAP, GAP);
                            egui::Grid::new("canvas_settings_tex_grid")
                                .num_columns(COLS)
                                .spacing([GAP, GAP])
                                .show(ui, |ui| {
                                    for (i, name) in names.iter().enumerate() {
                                        if i > 0 && i % COLS == 0 {
                                            ui.end_row();
                                        }
                                        let selected = current_name == Some(name.as_str());
                                        if let Some(act) = self.paper_thumb_tile(ui, name, tile, selected, has) {
                                            pick_tex = Some(act);
                                        }
                                    }
                                });
                        }
                        // Отступ между сеткой текстур и строками параметров.
                        ui.add_space(8.0);
                        if let Some(act) = pick_tex {
                            match act {
                                Some(name) => {
                                    let cur = if has { Some(p.name.as_str()) } else { None };
                                    if cur != Some(name.as_str()) {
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
                                    sel = None;
                                }
                            }
                        }

                        // Если текстура не найдена — предупреждение, как в прежней панели бумаги.
                        if has && p.texture.is_none() {
                            let warn = trf("Файл «{0}.bmp» не найден", &[&p.name]);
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
                        // В row() после подписи остаётся 4 px отступа и 4 px до правого края:
                        // ширина контролов считается от реально доступной области.
                        let ctrl_w = (avail - lw - 12.0).max(40.0);

                        // Масштаб: 10…500 %.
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
                        let seg_w = (ctrl_w / 2.0).max(30.0);
                        crate::sai_ui::row(ui, tr("Режим текстуры"), lw, has, |ui| {
                            let r = crate::sai_ui::tab_group(ui, &[
                                (tr("Монохромная"), tex_mode == TexColorMode::Mono, seg_w),
                                (tr("Исходные цвета"), tex_mode == TexColorMode::Original, seg_w),
                            ]);
                            if r[0].clicked() {
                                tex_mode = TexColorMode::Mono;
                            }
                            if r[1].clicked() {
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
                            let r = crate::sai_ui::tab_group(ui, &[
                                ("sai", color_mode == PaperColorMode::Sai, seg_w),
                                ("小p", color_mode == PaperColorMode::XiaoP, seg_w),
                            ]);
                            if r[0].clicked() {
                                color_mode = PaperColorMode::Sai;
                            }
                            if r[1].clicked() {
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
                            // квадратный график, ровно 4 узла на кривую.
                            crate::sai_ui::row(ui, tr("Кривая силы"), lw, has, |_ui| {});
                            let mut curves = paint_core::paper::sanitize_curves(&p.curve);
                            let mut curve_changed = false;
                            let side = (avail - 16.0).clamp(120.0, 264.0);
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
                                    if ui
                                        .add(egui::Button::new(tr("Сброс")).min_size(Vec2::new(64.0, crate::sai_ui::CTRL_H)))
                                        .clicked()
                                    {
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
                        ui.add_space(4.0);
                    });
                },
            );
        });

        // Полоска тяги высоты под содержимым — как в окне «Параметры кисти».
        let mut drag_dy = 0.0_f32;
        ui.horizontal(|ui| {
            let (_, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width().max(8.0), 8.0), Sense::drag());
            let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeVertical);
            if resp.dragged() {
                drag_dy += resp.drag_delta().y;
            }
        });
        if drag_dy != 0.0 {
            let nh = (h + drag_dy).clamp(160.0, list_cap);
            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("canvas_settings_body_h"), nh));
            ui.ctx().request_repaint();
        }

        // Один тонкий разделитель на всю высоту светлого тела, без «коробок» вокруг колонок.
        let divider_bottom = ui.min_rect().bottom();
        let ppp = ui.ctx().pixels_per_point().max(1.0);
        let x_px = (divider_x * ppp).floor();
        let top_px = (divider_top * ppp).round();
        let bottom_px = (divider_bottom * ppp).round();
        let line_rect = Rect::from_min_max(
            Pos2::new(x_px / ppp, top_px / ppp),
            Pos2::new((x_px + 1.0) / ppp, bottom_px / ppp),
        );
        ui.ctx()
            .layer_painter(ui.layer_id())
            .rect_filled(line_rect, 0.0, crate::sai_ui::gray(222));

        if let Some((id, name)) = rename_req {
            self.paper_preset_rename = Some((id, name));
        }

        // Кнопки панели пресетов.
        if import_pressed {
            let _ = std::fs::create_dir_all(&self.paper_presets.dir);
            let suggested = self.paper_presets.dir.join(format!("preset.{}", canvas_presets::EXT));
            if !self.native_dialog(crate::files::Ask::ImportCanvasPreset, &suggested) {
                self.status = tr("Окно выбора файла недоступно").to_string();
            }
        }
        if new_pressed && has {
            let default = if p.name.trim().is_empty() {
                tr("Новый пресет").to_string()
            } else {
                canvas_presets::clean_name("", &p.name)
            };
            self.paper_preset_ask_new = Some(default);
        }
        if save_pressed && has {
            if user_sel {
                if let Some(id) = sel.clone() {
                    match self.paper_presets.update(&id, &p) {
                        Ok(()) => self.status = tr("Пресет холста сохранён").to_string(),
                        Err(e) => self.status = trf("Не удалось сохранить {0}: {1}", &[&p.name, &e]),
                    }
                }
            } else {
                let default = if p.name.trim().is_empty() {
                    tr("Новый пресет").to_string()
                } else {
                    canvas_presets::clean_name("", &p.name)
                };
                self.paper_preset_ask_new = Some(default);
            }
        }
        if export_pressed {
            if user_sel {
                if let (Some(id), Some(item)) = (sel.clone(), sel.as_ref().and_then(|id| self.paper_presets.get(id).cloned())) {
                    let base = crate::settings::dir().unwrap_or_else(|| self.paper_presets.dir.clone());
                    let name = format!("{}.{}", crate::safe_file_stem(&item.name), canvas_presets::EXT);
                    let suggested = base.join(name);
                    if !self.native_dialog(crate::files::Ask::SaveCanvasPreset(id), &suggested) {
                        self.status = tr("Окно выбора файла недоступно").to_string();
                    }
                }
            } else if has_presets {
                let base = crate::settings::dir().unwrap_or_else(|| self.paper_presets.dir.clone());
                let suggested = base.join("GrazySAI-canvas-presets.zip");
                if !self.native_dialog(crate::files::Ask::SaveCanvasPresets, &suggested) {
                    self.status = tr("Окно выбора файла недоступно").to_string();
                }
            }
        }

        self.paper_preset_sel = sel;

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
        let bg = crate::sai_ui::gray(255);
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
                    FontId::proportional(18.0),
                    crate::sai_ui::dim(),
                );
            }
        }
        let edge = if selected {
            Stroke::new(2.0_f32, crate::sai_ui::select_edge())
        } else if resp.hovered() {
            Stroke::new(1.5_f32, crate::sai_ui::gray(140))
        } else {
            Stroke::new(1.0_f32, crate::sai_ui::border())
        };
        painter.rect_stroke(rect.shrink(0.5), 4.0, edge);

        // Крестик «убрать бумагу» на выбранной клетке при наведении.
        let mut badge = Rect::NOTHING;
        if selected && has_paper && resp.hovered() {
            let c = Pos2::new(rect.right() - 9.0, rect.top() + 9.0);
            badge = Rect::from_center_size(c, Vec2::splat(16.0));
            painter.circle_filled(c, 8.0, Color32::from_rgba_unmultiplied(30, 34, 42, 220));
            painter.line_segment(
                [c + Vec2::new(-3.5, -3.5), c + Vec2::new(3.5, 3.5)],
                Stroke::new(1.6_f32, Color32::WHITE),
            );
            painter.line_segment(
                [c + Vec2::new(3.5, -3.5), c + Vec2::new(-3.5, 3.5)],
                Stroke::new(1.6_f32, Color32::WHITE),
            );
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

/// Строка списка пресетов в духе боковых вкладок приложения: выбранная — светлая плашка с
/// сиреневой рамкой, у своих пресетов при наведении справа появляется крестик удаления,
/// правый щелчок тоже удаляет.
fn canvas_preset_row(ui: &mut egui::Ui, text: &str, selected: bool, width: f32, deletable: bool) -> RowAction {
    // Обычная плоская кнопка приложения (как вкладки/кнопки sai_ui): прямоугольные углы,
// одна рамка 1 px, выбранная — лавандовая заливка с сиреневой рамкой.
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, ROW_H), Sense::click());
    let p = ui.painter_at(rect);
    let (bg, edge) = if selected {
        (crate::sai_ui::select_bg(), crate::sai_ui::select_edge())
    } else if resp.hovered() {
        (crate::sai_ui::gray(232), crate::sai_ui::gray(170))
    } else {
        (crate::sai_ui::gray(240), crate::sai_ui::gray(185))
    };
    p.rect_filled(rect, 0.0, bg);
    p.rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0_f32, edge));
    let color = crate::sai_ui::ink();
    let max_w = (rect.width() - if deletable { 26.0 } else { 12.0 }).max(10.0);
    crate::sai_ui::fit_text(&p, Pos2::new(rect.left() + 8.0, rect.center().y), egui::Align2::LEFT_CENTER, text, max_w, 12.0, color);

    let mut badge = Rect::NOTHING;
    if deletable && resp.hovered() {
        let c = Pos2::new(rect.right() - 12.0, rect.center().y);
        badge = Rect::from_center_size(c, Vec2::splat(16.0));
        p.circle_filled(c, 7.0, Color32::from_rgba_unmultiplied(30, 34, 42, 200));
        p.line_segment(
            [c + Vec2::new(-3.0, -3.0), c + Vec2::new(3.0, 3.0)],
            Stroke::new(1.5_f32, Color32::WHITE),
        );
        p.line_segment(
            [c + Vec2::new(3.0, -3.0), c + Vec2::new(-3.0, 3.0)],
            Stroke::new(1.5_f32, Color32::WHITE),
        );
    }
    let ptr = ui.input(|i| i.pointer.interact_pos());
    let on_badge = deletable && ptr.is_some_and(|q| badge.contains(q));
    let mut act = RowAction { clicked: false, double: false, delete: false };
    if deletable && resp.secondary_clicked() {
        act.delete = true;
        return act;
    }
    if resp.clicked() {
        if on_badge {
            act.delete = true;
        } else {
            act.clicked = true;
            act.double = resp.double_clicked();
        }
    }
    if resp.double_clicked() && deletable && !on_badge {
        act.double = true;
    }
    if resp.hovered() && deletable && !badge.contains(ptr.unwrap_or(Pos2::ZERO)) {
        let tip = tr("Щелчок — применить пресет; двойной щелчок по имени — переименовать");
        let _ = resp.on_hover_text(tip);
    }
    act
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
