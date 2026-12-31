//! Быстрый путь для отпечатков-картинок (笔尖) на видеокарте.
//!
//! `paint-core` остаётся чистым CPU-кодом: он лишь собирает плитки и отдаёт их
//! зарегистрированному ускорителю (`TipGpu`). Если ускорителя нет или он вернул `false`,
//! работает прежний путь на процессоре — он остаётся запасным и эталонным.
//!
//! Ускоритель обязан менять `jobs` только при успехе: при `false` плитки остаются ровно
//! такими, какими были, и вызывающий продолжает счёт на CPU.

use crate::pixel::Px;
use crate::selection::Selection;
use crate::stroke::Stamp;
use crate::tile::{Key, Tile};
use std::sync::{Arc, Mutex};

/// Круглый/двоичный отпечаток для видеокарты: те же поля, что у `Placed` и `Shape::Sai`.
#[derive(Clone)]
pub struct AnalyticDab {
    /// 1 — табличный профиль, 2 — жёсткий край, 3 — «пятно», 4 — двоичное перо.
    pub kind: u8,
    pub x: f32,
    pub y: f32,
    pub inner: f32,
    pub edge: f32,
    pub outer: f32,
    /// Выпуклость формулы `((f³ − f)·a + f)` (для таблицы — 0).
    pub convex: f32,
    pub opacity: f32,
    pub profile: &'static [f32],
    /// `Shape::Saier.mask` есть — покрытие ограничивается картой жёсткой маски.
    pub masked: bool,
    pub group: u32,
}

/// Жёсткая форма штриха (`MaskDab`) для видеокарты.
#[derive(Clone, Copy)]
pub struct HardDab {
    pub x: f32,
    pub y: f32,
    pub inner: f32,
    pub edge: f32,
    pub a: f32,
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub group: u32,
}

/// Одна плитка 64×64 поля текстуры/пятна/шума (значения 0..255 построчно).
/// `hash` — 128-битный отпечаток содержимого: по нему видеокарта переиспользует
/// уже загруженный слой буфера; хэш считается один раз при выборке плитки.
#[derive(Clone)]
pub struct GrainTileGpu {
    pub data: Arc<[u8]>,
    pub hash: u128,
}

/// Прямоугольник плиток поля вокруг отпечатка (ряд-мажор от `tx0, ty0`).
#[derive(Clone)]
pub struct GrainPatchGpu {
    pub tx0: i32,
    pub ty0: i32,
    pub nx: i32,
    pub ny: i32,
    pub tiles: Vec<GrainTileGpu>,
}

/// Поля «пятна»/«шума»/текстуры и параметры их порогов для одного отпечатка.
/// Видеокарта берёт значение поля пикселя из плитки холста, к которой он относится.
#[derive(Clone)]
pub struct TipGrainGpu {
    pub blot: Option<GrainPatchGpu>,
    pub noise: Option<GrainPatchGpu>,
    pub tex: Option<GrainPatchGpu>,
    /// Коэффициенты порога «пятна» `[a, b, c]`.
    pub blot_coeff: [f32; 3],
    /// Коэффициенты порога «шума» `[a, b, c]`.
    pub noise_coeff: [f32; 3],
    /// Сила текстуры в 1/256 (как в `DabGrain::tex`).
    pub tex_strength: u32,
    /// Бит 0 — «翻转浓淡» полей, бит 1 — обычный вид `blot_flip_alpha`,
    /// бит 2 — «锐化», бит 3 — «翻转浓淡» текстуры.
    pub flags: u32,
}

/// Вторая форма двойной кисти для одного отпечатка (уже в координатах холста).
#[derive(Clone)]
pub struct DualDab {
    pub x: f32,
    pub y: f32,
    /// Радиус второй формы на холсте.
    pub radius: f32,
    pub hardness: f32,
    pub ratio: f32,
    pub cos: f32,
    pub sin: f32,
    /// Направление мазка (для одноосного разброса `both_axes = false`).
    pub dir_x: f32,
    pub dir_y: f32,
    pub mode: u8,
    pub primary_strength: f32,
    pub secondary_strength: f32,
    pub opacity: f32,
    pub flow: f32,
    pub scatter: f32,
    pub both_axes: bool,
    pub count: u8,
    pub flip: bool,
    pub stamp: Option<Arc<Stamp>>,
}

/// Один отпечаток-картинка либо круглый отпечаток, подготовленный для видеокарты.
#[derive(Clone)]
pub struct TipDab {
    pub stamp: Arc<Stamp>,
    /// `Some` — аналитический круглый/двоичный отпечаток (текстура `stamp` — пустышка).
    pub analytic: Option<AnalyticDab>,
    pub x: f32,
    pub y: f32,
    /// Половина ширины кисти в точках холста.
    pub r: f32,
    pub cos: f32,
    pub sin: f32,
    /// Сжатие поперёк направления (у отпечатка).
    pub ratio: f32,
    /// Непрозрачность обычного штриха (`Placed::opacity`).
    pub opacity: f32,
    /// Потолок покрытия (`Placed::cap`, 1/32768).
    pub cap: u32,
    /// Радиус отпечатка на холсте, за которым покрытие строго нулевое
    /// (`Shape::clip_r()`). Поле занимает прежнее место `density` в раскладке буфера.
    pub clip_r: f32,
    /// Прямоугольник отпечатка на холсте, включительно.
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    /// Процедурное зерно C3 для этого отпечатка (None — без зерна). Поле зерна
    /// видеокарта выпекает сама в общий буфер и читает по номеру слоя задания.
    pub grain: Option<crate::grain::ResolvedGrain>,
    /// Текстура/пятно/шум с порогами (None — только C3-зерно или без зерна).
    /// Поддерживается синхронным проходом `mask`; смешивающие проходы такие отпечатки
    /// не принимают и остаются на CPU.
    pub gpu_grain: Option<Arc<TipGrainGpu>>,
    /// Своя краска отпечатка (кисть-разброс с цветом у каждой формы), предумноженная:
    /// `[r·k, g·k, b·k, k]`. `None` — общая краска всей пачки.
    pub paint: Option<[f32; 4]>,
    /// Вторая кисть двойного отпечатка (`None` — обычная кисть).
    pub dual: Option<DualDab>,
}

/// Плитка покрытия обычного (несмешивающего) штриха.
pub struct MaskJob {
    pub key: Key,
    /// Старое покрытие; после успеха — новое.
    pub tile: Option<Tile<u16>>,
    /// Номера отпечатков из общего списка, в порядке наложения.
    pub dabs: Vec<usize>,
    /// Был ли хотя бы один пиксель с ненулевым вкладом.
    pub hit: bool,
    /// Старая карта жёсткой маски (`hard_mask`) плитки; после успеха — новая.
    pub hard: Option<Tile<u16>>,
    /// Изменилась ли карта жёсткой маски.
    pub hard_hit: bool,
    /// Потолок покрытия плитки (для отслеживания полностью набранных плиток).
    pub cap: u32,
    /// Все пиксели плитки после прохода достигли потолка.
    pub full: bool,
}

/// Плитка смешивающего штриха: пиксели слоя и карта потолка плотности.
pub struct LayJob {
    pub key: Key,
    /// Старые пиксели; после успеха — новые.
    pub pixels: Option<Tile<Px>>,
    /// Не используется: раньше — карта потолка плотности; оставлено ради ABI ускорителя.
    pub cov: Option<Tile<u16>>,
    pub dabs: Vec<usize>,
    pub hit: bool,
}

/// Задание плитке в видеопамятном проходе смешивающей кисти.
pub struct VramJob {
    pub key: Key,
    /// Номера отпечатков пачки, задевающих плитку, в порядке наложения.
    pub dabs: Vec<usize>,
    /// Был ли хоть один пиксель с вкладом (заполняет ускоритель).
    pub hit: bool,
}

/// Параметры влажного края, приведённые к рабочей шкале шейдера.
#[derive(Clone, Copy, Debug)]
pub struct VramWet {
    /// `WetEdge::edge_distance()` — расстояние до соседей в пикселях.
    pub edge_d: i32,
    pub wet01: f32,
    pub darken: f32,
    pub saturation: f32,
}

/// Задание накопления покрытия в плитке видеопамяти: `dabs` — индексы в общем списке `TipDab`.
pub struct VramCovJob {
    pub key: Key,
    pub dabs: Vec<usize>,
}

/// Параметры смесителя, сведённые на процессоре для одного шага на видеокарте.
#[derive(Clone, Copy, Debug)]
pub struct VramMix {
    pub blend: f32,
    pub dilution: f32,
    pub keep: f32,
    pub brush: [f32; 4],
}

/// Сетка уменьшенной копии слоя для «акварельного» размытия (`water_blur`) на видеокарте.
/// Клетки — средние k×k пикселей слоя в шкале Q20 (`0..=2^20`), кратно 4 каналам.
pub struct VramBlur {
    /// Уровень копии 0..=3, шаг клетки `k = 1 << level`.
    pub level: u32,
    /// Радиусы двух проходов скользящего среднего в клетках.
    pub r1: u32,
    pub r2: u32,
    /// Левый верхний угол сетки в клетках уровня (глобальные координаты).
    pub lx0: i32,
    pub ly0: i32,
    pub w: u32,
    pub h: u32,
    /// `w*h*4` значений `u32` (Q20, little-endian).
    pub grid: Vec<u32>,
    /// Плитки, уже лежащие в paint-слябе и пересекающие сетку: их клетки шейдер
    /// пересчитывает из сляба сам (в `grid` для них могут быть устаревшие данные).
    pub tiles: Vec<Key>,
}

/// Параметры одного отпечатка «小p» для видеокарты.
#[derive(Clone, Copy, Debug)]
pub struct VramXiaopDab {
    pub strength: f32,
    /// `strength.clamp(0, 1)` — доля, с которой запас тянется к холсту.
    pub keep: f32,
    pub colour: f32,
    /// Непрозрачность отпечатка (`Pending::opacity` / `Shape::opacity`).
    pub opacity: f32,
    /// Цвет кисти (предумноженный, 0..=1).
    pub paint: [f32; 4],
    /// Окно запаса этого отпечатка: левый верхний угол и сторона (`2r+1`).
    pub wx0: i32,
    pub wy0: i32,
    pub side: u32,
}

/// Свежее окно запаса «小p»: `side × side` клеток с началом `(wx0, wy0)`.
#[derive(Clone, Copy, Debug)]
pub struct VramXiaopInit {
    pub wx0: i32,
    pub wy0: i32,
    pub side: u32,
}

/// Ускоритель отпечатков-картинок. Реализация — `paint-app::gpu_tip` (wgpu).
pub trait TipGpu: Send + Sync {
    /// Наложить отпечатки в покрытие. `false` — не смог, нужен путь на CPU.
    fn mask(&self, dabs: &[TipDab], hard: &[HardDab], jobs: &mut [MaskJob]) -> bool;
    /// Наложить отпечатки смешивающей кисти в пиксели слоя.
    fn lay(&self, dabs: &[TipDab], jobs: &mut [LayJob], paint: [f64; 4], preserve: bool, sel: &Selection) -> bool;
    /// Загрузить образец узора на видеокарту (образец закреплён на холсте: центр `origin`,
    /// длинная сторона образца равна `diameter` точек холста, дальше повторяется).
    fn set_pattern(&self, _pattern: Option<&crate::pattern::ColorPattern>, _origin: [f32; 2], _diameter: f32) {}

    // ---- Видеопамять на время штриха (по умолчанию не поддерживается) ----
    // Пока `vram_begin`..`vram_end`, ускоритель держит три сляба плиток одного слоя:
    // чистую краску (`paint`), основу под мазком (`base`) и показываемое состояние
    // с влажным краем (`view`), плюс карту покрытия штриха (`cov`).

    /// Начать работу с видеопамятью на `cap` плиток.
    fn vram_begin(&self, _cap: u32) -> bool {
        false
    }
    /// Залить новые плитки: чистая краска и основа (слой до штриха). `None` — пустая плитка.
    fn vram_put(&self, _keys: &[Key], _paint: &[Option<&Tile<Px>>], _base: &[Option<&Tile<Px>>]) -> bool {
        false
    }
    /// Залить плитки карты покрытия штриха (`wet_cov`).
    fn vram_put_cov(&self, _keys: &[Key], _cov: &[&Tile<u16>]) -> bool {
        false
    }
    /// Накопить отпечатки в карту покрытия в видеопамяти без возврата на процессор.
    /// `mode = 0` — карта `wet_cov` (формула C3 V1), `mode = 1` — карта штриха (`mask`).
    fn vram_cov_add(&self, _dabs: &[TipDab], _jobs: &[VramCovJob], _mode: u32) -> bool {
        false
    }
    /// То же с формами жёсткой маски и полями «пятна»/шума/текстуры/текстуры (mode = 2 —
    /// обычное покрытие штриха). `hard` — новые формы этой пачки в порядке групп.
    fn vram_cov_add_full(&self, dabs: &[TipDab], jobs: &[VramCovJob], _hard: &[HardDab], mode: u32) -> bool {
        self.vram_cov_add(dabs, jobs, mode)
    }
    /// Включён ли показ активного штриха прямо из видеопамяти (без возврата плиток на CPU).
    fn live_preview(&self) -> bool {
        live_preview()
    }
    /// Ключи уже накопленного покрытия, соседние (3×3) с данными.
    fn vram_cov_neighbours(&self, _keys: &[Key]) -> Vec<Key> {
        Vec::new()
    }
    /// Все ключи накопленного в видеопамяти покрытия.
    fn vram_cov_keys(&self) -> Vec<Key> {
        Vec::new()
    }

        /// Суммы пикселей под пачкой: на плитку 4 суммы u16-значений (u32, без переполнения)
    /// и число точек. `view[i]` — читать показываемое состояние вместо чистой краски.
    fn vram_sample(&self, _dabs: &[TipDab], _jobs: &[VramJob], _view: &[bool], _sums: &mut Vec<[u32; 4]>, _counts: &mut Vec<u32>) -> bool {
        false
    }
    /// Наложить краску пачки в сляб чистой краски. `hit` у заданий заполняется.
    fn vram_lay(&self, _dabs: &[TipDab], _jobs: &mut [VramJob], _paint: [f64; 4], _preserve: bool) -> bool {
        false
    }
    /// Как `vram_lay`, но для узорного штриха: предпросмотр берётся из `paint`.
    fn vram_pattern_lay(&self, _dabs: &[TipDab], _jobs: &mut [VramJob], _preserve: bool) -> bool {
        false
    }
    /// Пересчитать показываемое состояние с влажным краем в сляб `view`. `hit` заполняется.
    fn vram_preview(&self, _jobs: &mut [VramJob], _wet: VramWet) -> bool {
        false
    }
    /// Выгрузить плитки на процессор: из `view` (где `view[i]`) или из чистой краски.
    fn vram_flush(&self, _keys: &[Key], _view: &[bool], _target: &mut std::collections::HashMap<Key, Tile<Px>>) -> bool {
        false
    }
    /// Несмешивающая кисть (и ластик/перо эффектов): покрытие уже в слое `cov`, основа — в `base`.
    fn vram_wet_plain(&self, _keys: &[Key], _preserve: bool, _rgb: [u8; 3], _wet: VramWet, _erase: bool, _effect: Option<crate::blend::BlendMode>) -> bool {
        false
    }
    /// Забыть видеопамять штриха.
    fn vram_end(&self) {}
    /// Один шаг цепочки на видеокарте без ожидания: выборка цвета → смеситель → (размытие) →
    /// наложение → (при влажном крае) предпросмотр. `do_lay = false` — только размытие
    /// («Размытие» и порог размытия). Возвращает `false`, если не смог.
    fn vram_step(&self, _dabs: &[TipDab], _sample_jobs: &[VramJob], _jobs: &[VramJob], _pkeys: &[Key], _sample_view: &[bool], _mix: VramMix, _wet: Option<VramWet>, _preserve: bool, _blur: Option<&VramBlur>, _do_lay: bool) -> bool { false }
    /// Цепочка одиночных отпечатков за один залп: для каждого отпечатка выборка среднего цвета
    /// по его плиткам (`tiles` — до 4 шт. на отпечаток: `[key, slot, hit, valid]`) → обновление
    /// общего `mix_state` → наложение. `keys` — плитки для отметок попаданий.
    fn vram_step_fused(&self, _dabs: &[TipDab], _tiles: &[[u32; 4]], _keys: &[Key], _batches: &[[u32; 4]], _stages: &[[f32; 4]], _brush: [f32; 4], _preserve: bool) -> bool { false }
    /// Слоты видеопамяти для плиток `keys` (по порядку); `None`, если какая-то плитка не заведена.
    fn vram_slots(&self, _keys: &[Key]) -> Option<Vec<u32>> { None }
    /// Шаг «小p» на видеокарте: размытие (если есть) → перенос запаса и цвет кисти по
    /// отпечаткам (последовательно) → предпросмотр края. `init` — заново залить окно запаса
    /// из paint-сляба. Возвращает `false`, если не смог.
    fn vram_xiaop_step(&self, _dabs: &[TipDab], _par: &[VramXiaopDab], _init: Option<VramXiaopInit>, _blur: Option<&VramBlur>, _jobs: &[VramJob], _pkeys: &[Key], _wet: Option<VramWet>, _preserve: bool) -> bool { false }
    /// Дождаться шага «小p»: ключи изменённых плиток и отметки предпросмотра.
    fn vram_poll_xiaop(&self, _dirty: &mut Vec<Key>, _prev: &mut Vec<bool>) -> bool { false }
    /// Дождаться всех шагов `vram_step` и получить отметки попаданий по пачкам.
    fn vram_poll_hits(&self, _lay: &mut Vec<Vec<bool>>, _prev: &mut Vec<Vec<bool>>) -> bool { false }
    /// Выбросить накопленные отметки попаданий предпросмотра, не дожидаясь их чтения.
    fn vram_drop_pending(&self) {}
    /// Как `vram_poll_hits`, и в том же ожидании скопировать на процессор плитки чистой краски,
    /// отмеченные попаданием, для ключей с `masks[batch][i] == true` в `target`.
    /// `None` — путь не поддержан (нужно вызвать `vram_poll_hits` и `vram_flush`),
    /// `Some(false)` — ошибка/откат на CPU.
    fn vram_poll_hits_flush(
        &self,
        _masks: &[Vec<bool>],
        _target: &mut std::collections::HashMap<Key, Tile<Px>>,
        _lay: &mut Vec<Vec<bool>>,
        _prev: &mut Vec<Vec<bool>>,
    ) -> Option<bool> {
        None
    }
    /// Краска последней пачки, посчитанная на видеокарте (`None` — ещё не было).
    fn vram_last_paint(&self) -> Option<[f64; 4]> { None }
}

static LIVE_PREVIEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Включить/выключить показ активного штриха из видеопамяти (выставляет UI-поток, когда
/// GPU-кадр действительно рисует стек слоёв без корректирующих слоёв).
pub fn set_live_preview(on: bool) {
    LIVE_PREVIEW.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn live_preview() -> bool {
    LIVE_PREVIEW.load(std::sync::atomic::Ordering::Relaxed)
}

static ACCEL: Mutex<Option<Arc<dyn TipGpu>>> = Mutex::new(None);

/// Поставить ускоритель (один раз при запуске). `None` — выключить.
pub fn set(accel: Option<Arc<dyn TipGpu>>) {
    *ACCEL.lock().unwrap_or_else(|e| e.into_inner()) = accel;
}

pub fn get() -> Option<Arc<dyn TipGpu>> {
    ACCEL.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Пустая текстура-заглушка для аналитических отпечатков (шейдер ветвится по `kind`).
pub fn empty_stamp() -> Arc<Stamp> {
    static EMPTY: std::sync::LazyLock<Arc<Stamp>> = std::sync::LazyLock::new(|| Arc::new(Stamp::new(1, 1, vec![0], None)));
    EMPTY.clone()
}

/// Включён ли GPU-путь для этого отпечатка: только чистая картинка без собственных
/// цветов и без маски формы. Процедурное зерно C3 и поля «пятна»/«шума»/текстуры
/// видеокарта считает сама, поэтому они путь не отключают.
pub fn pure_tip(stamp: &Stamp, grain: Option<&crate::stroke::Grain>, has_mask: bool) -> bool {
    let _ = grain;
    !(stamp.color.is_some() || has_mask)
}
