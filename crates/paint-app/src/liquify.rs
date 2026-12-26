//! Инструмент «Пластика» в интерфейсе: настройки, сбор слоёв, мазки и одна запись истории.

use crate::gpu_filter;
use crate::gpu_liquify;
use crate::i18n::{tr, tr_any, trf};
use eframe::egui::{self, Vec2};
use crate::{PaintApp, Tool};
use paint_core::tile::Key;
use paint_core::Layer;
use paint_brush::ToolKind;

/// Обычные растровые слои под «пластику»: текущий, группа или все видимые.
fn collect_all(layers: &[Layer], prefix: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    for (i, layer) in layers.iter().enumerate() {
        prefix.push(i);
        match &layer.children {
            Some(children) => collect_all(children, prefix, out),
            None if layer.visible && layer.paintable() && layer.adjust.is_none() => {
                out.push(prefix.clone());
            }
            _ => {}
        }
        prefix.pop();
    }
}

fn collect_group(layers: &[Layer], prefix: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    collect_all(layers, prefix, out);
}

fn targets(doc: &paint_core::Document, selected: &[usize], target: u8) -> Result<Vec<Vec<usize>>, String> {
    let mut out = Vec::new();
    match target {
        1 => {
            // Группой может быть как сам выбранный узел, так и родитель выбранного слоя.
            let mut group: Vec<usize> = if doc.layer(selected).map(|l| l.children.is_some()).unwrap_or(false) {
                selected.to_vec()
            } else if selected.len() >= 2 {
                selected[..selected.len() - 1].to_vec()
            } else {
                return Err("Нет группы: выберите слой внутри группы".into());
            };
            let Some(layer) = doc.layer(&group) else {
                return Err("Группа не найдена".into());
            };
            let Some(children) = &layer.children else {
                return Err("Выбранный слой не в группе".into());
            };
            collect_group(children, &mut group, &mut out);
        }
        2 => {
            collect_all(&doc.layers, &mut Vec::new(), &mut out);
        }
        _ => {
            let Some(layer) = doc.layer(selected) else {
                return Err("Слой не найден".into());
            };
            if !layer.paintable() || layer.adjust.is_some() || layer.children.is_some() {
                return Err("Пластика работает с обычным слоем без запрета рисования".into());
            }
            out.push(selected.to_vec());
        }
    }
    if out.is_empty() {
        Err("Нет слоёв для пластики".into())
    } else {
        Ok(out)
    }
}

/// Ошибки gpu_liquify приходят строками на русском (они же ключи переводов).
/// Для строки с динамической причиной переводим шаблон и подставляем причину.
fn status_text(error: &str) -> String {
    if let Some(rest) = error.strip_prefix("Пластика недоступна: ") { // не перевод
        return tr("Пластика недоступна: {e}").replace("{e}", rest);
    }
    tr_any(error)
}

impl PaintApp {
    /// Начать сессию: все плитки целевых слоёв уходят в видеопамять.
    pub(crate) fn liquify_begin(&mut self) -> bool {
        if self.liquify_session.is_some() {
            return true;
        }
        let Some(gpu) = gpu_filter::current() else {
            self.status = tr("Пластике нужна видеокарта (wgpu)").into();
            return false;
        };
        let layers = match targets(&self.doc, &self.selected, self.liquify_target) {
            Ok(v) => v,
            Err(e) => {
                self.status = status_text(&e);
                return false;
            }
        };
        match gpu_liquify::Session::new(gpu.device.clone(), gpu.queue.clone(), &self.doc, layers, self.selected.clone(), self.liquify_target, self.active_tab) {
            Ok(mut session) => {
                session.mode = self.liquify_mode;
                // Первая отправка шейдеров компилируется драйвером десятки мс: прогреваем
                // оба конвейера при включении инструмента, а не в первом кадре мазка.
                session.warmup();
                let _ = crate::gpu_live::with_state(|st| st.warmup());
                self.liquify_session = Some(session);
                true
            }
            Err(e) => {
                self.status = status_text(&e);
                false
            }
        }
    }

    /// Одна запись истории; вызывается при смене инструмента или вкладки.
    pub(crate) fn liquify_commit(&mut self) {
        let Some(mut session) = self.liquify_session.take() else { return };
        self.liquify_last = None;
        if session.tab != self.active_tab {
            return;
        }
        if session.mark != self.doc.history_mark() {
            return;
        }
        let changes = session.take_changes(&self.doc);
        if !changes.is_empty() {
            self.doc.commit_tiles_many(changes);
            self.dirty = true;
            self.thumbs.clear();
        }
    }

    /// Закрыть текущий мазок отдельной записью истории. Сессия остаётся живой: поле
    /// смещения на видеокарте не сбрасывается, поэтому следующий мазок продолжает
    /// деформацию, но в истории каждый мазок — свой шаг.
    fn liquify_commit_step(&mut self) {
        let Some(session) = self.liquify_session.as_mut() else { return };
        if !session.changed || session.tab != self.active_tab || session.mark != self.doc.history_mark() {
            return;
        }
        let changes = session.take_changes(&self.doc);
        session.changed = false;
        if changes.is_empty() {
            return;
        }
        self.doc.commit_tiles_many(changes);
        self.dirty = true;
        self.thumbs.clear();
        let mark = self.doc.history_mark();
        if let Some(session) = self.liquify_session.as_mut() {
            session.mark = mark;
        }
    }

    /// Отмена: пиксели последней записи истории возвращаются на место (текущий мазок
    /// пропадает, уже записанные остаются).
    pub(crate) fn liquify_cancel(&mut self) {
        let Some(session) = self.liquify_session.take() else { return };
        self.liquify_last = None;
        if session.tab != self.active_tab || session.mark != self.doc.history_mark() {
            return;
        }
        let keys = session.restore(&mut self.doc);
        if self.gpu_live_active || self.gpu_live_hold || self.gpu_live_end_frame {
            self.gpu_live_release_to_cpu();
        }
        self.invalidate(keys);
        self.dirty = true;
        self.thumbs.clear();
    }

    /// Сменить/закрыть инструмент, слой, вкладку, отменить — здесь же ставится запись истории.
    pub(crate) fn liquify_tick(&mut self, ctx: &egui::Context) {
        let active = self.tool == Tool::Brush && self.kind() == ToolKind::Liquify;
        if !active {
            self.liquify_commit();
            return;
        }
        // Alt — пипетка: пластика сразу становится отдельной записью истории, а сессию
        // не пересоздаём, пока Alt зажат (иначе каждый кадр заново заливали бы слои в GPU).
        if ctx.input(|i| i.modifiers.alt) {
            self.liquify_commit();
            return;
        }
        if self.liquify_session.is_none() {
            // Как в C3: при включении инструмента содержимое слоёв сразу уходит в видеопамять.
            self.liquify_begin();
        }
        let Some(session) = &self.liquify_session else { return };
        if session.tab != self.active_tab {
            self.liquify_session = None;
            self.liquify_last = None;
            return;
        }
        if session.mark != self.doc.history_mark() {
            // историю изменили (отмена/повтор): показ уже вернулся, сессию просто бросаем
            self.liquify_session = None;
            self.liquify_last = None;
            return;
        }
        if session.selected != self.selected || session.target != self.liquify_target || session.mode != self.liquify_mode {
            self.liquify_commit();
        }
    }

    /// Нажатие: начинаем мазок (сессия могла ещё не быть создана).
    pub(crate) fn liquify_press(&mut self, p: Vec2) {
        // если прошлый мазок не закрылся (потеряли отпускание), он всё равно станет шагом
        self.liquify_commit_step();
        if self.liquify_begin() {
            self.liquify_last = Some(p);
        }
    }

    /// Движение: шаги как в C3 — не чаще минимального расстояния, не больше двух на кадр.
    pub(crate) fn liquify_move(&mut self, p: Vec2) {
        let Some(last) = self.liquify_last else { return };
        let size = self.brushes[self.brush].params.size;
        let hardness = self.brushes[self.brush].params.hardness;
        let strength = self.brushes[self.brush].params.density;
        let radius = (size * 0.5).max(4.0);
        let minimum = (1.25f32).max((6.0f32).min(radius * 0.012));
        let (dx, dy) = (p.x - last.x, p.y - last.y);
        let distance = (dx * dx + dy * dy).sqrt();
        if distance < minimum {
            return;
        }
        let steps = ((distance / 64.0).ceil() as usize).clamp(1, 2);
        let points: Vec<([f32; 2], [f32; 2])> = (1..=steps)
            .map(|i| {
                let center = [last.x + dx * (i as f32 / steps as f32), last.y + dy * (i as f32 / steps as f32)];
                (center, [dx / steps as f32, dy / steps as f32])
            })
            .collect();
        // Показ «пластики» ведёт видеокарта тем же путём, что и обычный мазок: иначе каждый
        // шаг пересчитывал бы все затронутые плитки на CPU (с «линиями» это десятки мс).
        if !self.gpu_live_active && self.gpu_live_eligible_view() && self.view_disp_ready() {
            self.gpu_live_active = true;
            self.gpu_live_end_frame = false;
            if std::env::var("PAINT_GPU_LIVE_DEBUG").as_deref() == Ok("1") {
                crate::dlog::line(String::from("gpu_live: on (liquify)"));
            }
        }
        let want_live = self.gpu_live_active;
        let used_live = want_live;
        let mut changed = Vec::new();
        {
            let Some(session) = self.liquify_session.as_mut() else { return };
            // В режиме GPU-показа искажённые плитки пишутся прямо в атлас видеокарты:
            // без чтения на процессор, без обратной загрузки и без ожидания GPU в кадре.
            let res = if want_live {
                session.steps_live(&points, radius, hardness, strength, self.liquify_mode)
            } else {
                session.steps(&mut self.doc, &points, radius, hardness, strength, self.liquify_mode)
            };
            match res {
                Ok(list) => changed.extend(list),
                Err(e) => {
                    self.status = status_text(&e);
                    self.liquify_last = Some(p);
                    return;
                }
            }
        }
        if changed.is_empty() {
            self.liquify_last = Some(p);
            return;
        }
        let gpu_on = self.gpu_live_active;
        let has_la = paint_core::document::has_line_art_visible(&self.doc.layers);
        let (tw, th) = (self.doc.width.div_ceil(64) as i32, self.doc.height.div_ceil(64) as i32);
        let mut all_keys: Vec<Key> = Vec::new();
        if gpu_on {
            for (path, keys) in &changed {
                if !used_live {
                    if let Some(uid) = self.doc.layer(path).map(|l| l.uid) {
                        self.gpu_live_note_layer(uid, keys);
                    }
                }
                all_keys.extend(keys.iter().copied());
            }
            if used_live {
                self.gpu_live_note_dirty(&all_keys);
            }
        } else {
            for (_, keys) in &changed {
                all_keys.extend(keys.iter().copied());
            }
        }
        // У «линий» поле плитки берёт 10 px соседей: при сдвиге пикселей у края плитки
        // нужно пересчитать и соседей, иначе на стыке остаётся старая линия (разрыв).
        if has_la {
            let mut extra: Vec<Key> = Vec::new();
            for &(x, y) in &all_keys {
                for dy in -1..=1i32 {
                    for dx in -1..=1i32 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let (nx, ny) = (x + dx, y + dy);
                        if nx >= 0 && ny >= 0 && nx < tw && ny < th {
                            extra.push((nx, ny));
                        }
                    }
                }
            }
            extra.sort_unstable();
            extra.dedup();
            if gpu_on {
                self.gpu_live_note_dirty(&extra);
            }
            all_keys.extend(extra);
        }
        all_keys.sort_unstable();
        all_keys.dedup();
        self.invalidate(all_keys);
        self.dirty = true;
        self.thumbs.clear();
        self.liquify_last = Some(p);
    }

    /// Перенести показанные с видеокарты плитки текущего мазка в документ (одно чтение).
    /// Вызывается на отпускании кисти и при вынужденном возврате к CPU-показу.
    pub(crate) fn liquify_finish_live(&mut self) {
        if !self.liquify_session.as_ref().is_some_and(|s| s.live_pending()) {
            return;
        }
        let res = {
            let Some(session) = self.liquify_session.as_mut() else { return };
            session.finish_live(&mut self.doc)
        };
        match res {
            Ok(list) => {
                let mut keys: Vec<Key> = Vec::new();
                for (_, ks) in &list {
                    keys.extend(ks.iter().copied());
                }
                keys.sort_unstable();
                keys.dedup();
                if !keys.is_empty() {
                    self.invalidate(keys);
                    self.dirty = true;
                    self.thumbs.clear();
                }
            }
            Err(e) => self.status = status_text(&e),
        }
    }

    pub(crate) fn liquify_end(&mut self) {
        self.liquify_last = None;
        self.liquify_finish_live();
        // каждый мазок (нажал–протянул–отпустил) — отдельный шаг истории
        self.liquify_commit_step();
        if self.gpu_live_active {
            self.gpu_live_end_frame = true;
            if let Some(c) = &self.ctx {
                c.request_repaint();
            }
        }
    }

    /// Панель настроек: только размер, жёсткость и область действия.
    pub(crate) fn liquify_panel(&mut self, ui: &mut egui::Ui, lw: f32, w: f32) {
        ui.label(tr("Пластика"));
        let params = &mut self.brushes[self.brush].params;
        // размер правят полосой — кружок настоящего размера показывается в центре холста
        let mut size_drag = false;
        crate::sai_ui::row(ui, tr("Размер"), lw, true, |ui| {
            let mut v = params.size;
            let text = format!("{v:.0}");
            let r = crate::sai_ui::bar(ui, &mut v, 1.0, 2000.0, text, w, true);
            if r.changed() {
                params.size = v.round().clamp(1.0, 2000.0);
            }
            if r.changed() || r.is_pointer_button_down_on() {
                size_drag = true;
            }
        });
        crate::sai_ui::row(ui, tr("Плотность"), lw, true, |ui| {
            let mut v = params.density * 100.0;
            let text = format!("{v:.0}");
            if crate::sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, true).changed() {
                params.density = (v / 100.0).clamp(0.0, 1.0);
            }
        });
        crate::sai_ui::row(ui, tr("Жесткость"), lw, true, |ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            for (i, step) in paint_core::brush::HARDNESS_STEPS.iter().enumerate() {
                let sel = (params.hardness - step).abs() < 0.01;
                if crate::sai_ui::icon_button(
                    ui,
                    Vec2::new(w / 5.0 - 1.0, 16.0),
                    sel,
                    true,
                    &trf("Ступень {0}", &[&(i + 1)]),
                    |p, r, c| crate::sai_ui::hardness_icon(p, r, i, c),
                )
                .clicked()
                {
                    params.hardness = *step;
                }
            }
        });
        ui.label(tr("Область:"));
        ui.radio_value(&mut self.liquify_target, 0, tr("Текущий слой"));
        ui.radio_value(&mut self.liquify_target, 1, tr("Группа"));
        ui.radio_value(&mut self.liquify_target, 2, tr("Все слои"));
        ui.label(tr("Режим:"));
        ui.radio_value(&mut self.liquify_mode, 0, tr("Перемещение"));
        ui.radio_value(&mut self.liquify_mode, 1, tr("Расширение"));
        ui.radio_value(&mut self.liquify_mode, 2, tr("Сжатие"));
        if size_drag {
            self.size_preview_touch(ui.ctx());
        }
    }
}
