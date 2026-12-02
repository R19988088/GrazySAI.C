//! «Листок» в интерфейсе: обводка, заливка на GPU, одна запись истории.

use crate::gpu_filter;
use crate::gpu_willow;
use crate::i18n::tr;
use eframe::egui::{self, Vec2};
use crate::{PaintApp, Tool};
use paint_brush::ToolKind;

/// C3's mask sampling step, in document pixels. Points are emitted by distance along the
/// segment, never by event rate: a fast flick and a slow drag produce the same spacing.
const WILLOW_POINT_SPACING: f32 = 4.0;
/// C3's `cleanedPoints` threshold for the release point.
const WILLOW_CLEAN_DISTANCE: f32 = 0.75;

impl PaintApp {
    /// Начать сессию: пиксели текущего слоя уходят в видеопамять.
    pub(crate) fn willow_begin(&mut self) -> bool {
        if self.willow_session.is_some() {
            return true;
        }
        let Some(gpu) = gpu_filter::current() else {
            self.status = tr("Листку нужна видеокарта (wgpu)").into();
            return false;
        };
        let path = self.selected.clone();
        let Some(layer) = self.doc.layer(&path) else {
            self.status = tr("Слой не найден").into();
            return false;
        };
        if !layer.paintable() || layer.adjust.is_some() || layer.children.is_some() {
            self.status = tr("Листок работает с обычным слоем без запрета рисования").into();
            return false;
        }
        let pixels = layer.pixels.clone();
        match gpu_willow::Session::new(gpu.device.clone(), gpu.queue.clone(), &self.doc, path, pixels, self.active_tab) {
            Ok(session) => {
                self.willow_session = Some(session);
                self.willow_points.clear();
                true
            }
            Err(e) => {
                self.status = e;
                false
            }
        }
    }

    /// Одна запись истории; вызывается при отпускании, смене инструмента или вкладки.
    pub(crate) fn willow_commit(&mut self) {
        let Some(session) = self.willow_session.take() else { return };
        self.willow_last = None;
        self.willow_points.clear();
        if session.tab != self.active_tab {
            return;
        }
        if session.mark != self.doc.history_mark() {
            return;
        }
        let changes = session.commit_changes(&self.doc);
        if !changes.is_empty() {
            self.doc.commit_tiles_many(changes);
            self.dirty = true;
            self.thumbs.clear();
        }
    }

    /// Записать текущий штрих, но оставить сессию и пиксели в видеопамяти для следующего.
    pub(crate) fn willow_commit_keep(&mut self) {
        let Some(session) = self.willow_session.as_ref() else { return };
        if session.tab != self.active_tab || session.mark != self.doc.history_mark() {
            self.willow_session = None;
            self.willow_last = None;
            self.willow_points.clear();
            return;
        }
        let changes = session.commit_changes(&self.doc);
        let keys: Vec<_> = changes.iter().flat_map(|(_, tiles)| tiles.iter().map(|(k, _)| *k)).collect();
        if !changes.is_empty() {
            self.doc.commit_tiles_many(changes);
            self.dirty = true;
            self.thumbs.clear();
        }
        if let Some(session) = self.willow_session.as_mut() {
            session.rebase(&self.doc, &keys);
        }
    }

    /// Сменить/закрыть инструмент, слой, вкладку, отменить — здесь же ставится запись истории.
    pub(crate) fn willow_tick(&mut self) {
        let active = self.tool == Tool::Brush && self.kind() == ToolKind::Willow;
        if !active {
            self.willow_commit();
            return;
        }
        if self.willow_session.is_none() {
            // При включении инструмента пиксели слоя сразу уходят в видеопамять.
            self.willow_begin();
        }
        let Some(session) = &self.willow_session else { return };
        if session.tab != self.active_tab {
            self.willow_session = None;
            self.willow_last = None;
            self.willow_points.clear();
            return;
        }
        if session.mark != self.doc.history_mark() {
            self.willow_session = None;
            self.willow_last = None;
            self.willow_points.clear();
            return;
        }
        if session.path() != self.selected.as_slice() {
            self.willow_commit();
        }
    }

    /// Нажатие: начинаем обводку.
    pub(crate) fn willow_press(&mut self, p: Vec2) {
        if !self.willow_begin() {
            return;
        }
        self.willow_points.clear();
        self.willow_points.push(p);
        self.willow_last = Some(p);
    }

    /// Движение: точки ставятся через каждые 4 px пути, а не по частоте событий.
    /// Так быстрый взмах и медленное ведение дают одинаковую плотность обводки.
    pub(crate) fn willow_move(&mut self, p: Vec2) {
        let Some(last) = self.willow_last else { return };
        let (dx, dy) = (p.x - last.x, p.y - last.y);
        let distance = (dx * dx + dy * dy).sqrt();
        if distance < WILLOW_POINT_SPACING {
            return;
        }
        let (ux, uy) = (dx / distance, dy / distance);
        let mut step = WILLOW_POINT_SPACING;
        while step <= distance + 1e-6 {
            self.willow_points.push(last + Vec2::new(ux * step, uy * step));
            step += WILLOW_POINT_SPACING;
        }
        if let Some(&sample) = self.willow_points.last() {
            self.willow_last = Some(sample);
        }
        self.willow_refresh();
    }

    /// Отпускание: добавить последнюю точку пути, даже если до шага 4 px не хватило.
    pub(crate) fn willow_finish_point(&mut self, p: Vec2) {
        let Some(last) = self.willow_last else { return };
        let (dx, dy) = (p.x - last.x, p.y - last.y);
        if (dx * dx + dy * dy).sqrt() > WILLOW_CLEAN_DISTANCE {
            self.willow_points.push(p);
            self.willow_last = Some(p);
        }
    }

    /// Пересчитать заливку по текущим точкам (GPU) и показать плитки.
    fn willow_refresh(&mut self) {
        let color = self.color();
        let rgba = [color.r() as f32 / 255.0, color.g() as f32 / 255.0, color.b() as f32 / 255.0];
        let opacity = self.willow_opacity as f32 / 100.0;
        let aa = self.willow_aa;
        let points = self.willow_points.clone();
        let Some(session) = self.willow_session.as_mut() else { return };
        match session.preview(&mut self.doc, &points, rgba, opacity, aa) {
            Ok(keys) => {
                self.invalidate(keys);
                self.dirty = true;
                self.thumbs.clear();
            }
            Err(e) => self.status = e,
        }
    }

    /// Отпускание: последняя заливка и одна запись истории; сессия остаётся в памяти.
    pub(crate) fn willow_end(&mut self) {
        if self.willow_session.is_some() && self.willow_points.len() >= 3 {
            self.willow_refresh();
            self.willow_commit_keep();
        }
        self.willow_last = None;
        self.willow_points.clear();
    }

    /// Панель настроек: непрозрачность и сглаживание края.
    pub(crate) fn willow_panel(&mut self, ui: &mut egui::Ui, lw: f32, w: f32) {
        ui.label(tr("Листок"));
        crate::sai_ui::row(ui, tr("Непрозрачность"), lw, true, |ui| {
            let mut v = self.willow_opacity as f32;
            let text = format!("{v:.0}%");
            if crate::sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, true).changed() {
                self.willow_opacity = v.round().clamp(0.0, 100.0) as u8;
            }
        });
        ui.checkbox(&mut self.willow_aa, tr("Сглаживание края"));
        ui.add_space(4.0);
        ui.label(tr("Пиксели слоя уходят в видеопамять; одна запись истории — при отпускании."));
    }
}
