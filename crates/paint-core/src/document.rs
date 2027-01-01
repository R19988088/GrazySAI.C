//! Документ: холст, стопка слоёв, отмена и повтор, сведение в картинку.

use crate::blend::composite;
use crate::layer::{Layer, TileBackup};
use crate::pixel::{from_f32, to_f32, to_rgba8, Px, ONE};
use crate::selection::{Combine, Selection};
use crate::stroke::Stroke;
use crate::tile::{ColorMap, Key, MaskMap, Tile, TILE, TILE_LEN};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

/// Шаг истории. Обратный шаг получается при выполнении (`Document::apply_op`).
enum Op {
    /// Вернуть плитки слоя к сохранённому виду.
    Tiles { path: Vec<usize>, tiles: TileBackup },
    /// То же, но плитки уже сжаты для истории (LZ4, без потерь).
    TilesPacked { path: Vec<usize>, packed: crate::history_pack::PackedTiles },
    /// То же, плитки выгружены на диск (`history_disk`).
    TilesOnDisk { path: Vec<usize>, spill: crate::history_disk::Spill },
    /// Вставить слой на место `path` (последний номер — место в стопке).
    Insert { path: Vec<usize>, layer: Box<Layer> },
    /// Убрать слой с места `path`.
    Remove { path: Vec<usize> },
    /// Заменить выделение (обратный шаг — прежнее выделение).
    Selection { mask: MaskMap },
    /// Заменить кривые слоя контура или фигур (обратный шаг — прежние кривые).
    Vector { path: Vec<usize>, vector: Option<crate::layer::VectorData> },
    /// Заменить сцену слоя 3D (обратный шаг — прежняя сцена).
    Scene { path: Vec<usize>, scene: Option<Box<crate::layer::Scene3dData>> },
    /// Заменить метки папки анимации (обратный шаг — прежние).
    Anim { path: Vec<usize>, anim: Option<Box<crate::anim::AnimTrack>> },
    /// Заменить марионетку слоя (обратный шаг — прежняя); пиксели пересчитывает `update_puppets`.
    Puppet { path: Vec<usize>, puppet: Option<Box<crate::puppet::Puppet>> },
    /// Заменить маску слоя (обратный шаг — прежняя маска).
    Mask { path: Vec<usize>, mask: Option<crate::layer::LayerMask> },
    /// Заменить весь холст: размер, слои, выделение (для действий над холстом).
    Canvas { width: u32, height: u32, layers: Vec<Layer>, selection: MaskMap },
}

/// Вид шага истории (по убыванию важности для подписи).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Canvas,
    NewLayer,
    DeleteLayer,
    Mask,
    Vector,
    Scene3d,
    Paint,
    Selection,
    Other,
}

/// Подпись шага: вид и слой, если он понятен.
#[derive(Clone, Debug, PartialEq)]
pub struct StepInfo {
    pub kind: StepKind,
    pub layer: Option<String>,
}

/// Одно действие пользователя: шаги выполняются по порядку, отмена — обратными шагами в обратном
/// порядке.
struct HistoryEntry(Vec<Op>);

/// Шагов отмены не больше этого — как в SAI (100).
pub const HISTORY_STEPS: usize = 100;
/// Общий предел памяти истории (2 ГБ): плитки сжимаются LZ4, а при переполнении
/// отпускаются самые старые шаги. На диск история не пишется.
pub const HISTORY_BYTES: usize = 2 << 30;

impl HistoryEntry {
    /// Новый шаг: плитки сразу упаковываются, пока они ещё есть целиком.
    fn new(ops: Vec<Op>) -> Self {
        Self(
            ops.into_iter()
                .map(|op| match op {
                    Op::Tiles { path, tiles } => Op::TilesPacked { path, packed: crate::history_pack::PackedTiles::pack(&tiles) },
                    other => other,
                })
                .collect(),
        )
    }

    /// Сколько памяти занимает шаг (плитки и слои — по их пикселям).
    fn bytes(&self) -> usize {
        fn layer_bytes(l: &Layer) -> usize {
            l.pixels.tiles.len() * TILE_LEN * 8 + l.children.as_ref().map_or(0, |c| c.iter().map(layer_bytes).sum())
        }
        self.0
            .iter()
            .map(|op| match op {
                Op::Tiles { tiles, .. } => tiles.iter().filter(|(_, t)| t.is_some()).count() * TILE_LEN * 8,
                Op::TilesPacked { packed, .. } => packed.bytes(),
                Op::Insert { layer, .. } => layer_bytes(layer),
                Op::Canvas { layers, selection, .. } => layers.iter().map(layer_bytes).sum::<usize>() + selection.tiles.len() * TILE_LEN * 2,
                Op::Selection { mask } => mask.tiles.len() * TILE_LEN * 2,
                Op::Vector { vector, .. } => vector.as_ref().map_or(0, |v| v.raw.len()),
                Op::Scene { scene, .. } => scene.as_ref().map_or(0, |s| s.state.len()),
                Op::Anim { anim, .. } => anim.as_ref().map_or(0, |a| a.keys.len() * 16),
                Op::Puppet { puppet, .. } => puppet.as_ref().map_or(0, |p| p.source.tiles.len() * TILE_LEN * 8 + p.pins.len() * 64),
                Op::Remove { .. } | Op::TilesOnDisk { .. } => 0,
                Op::Mask { mask, .. } => mask.as_ref().map_or(0, |m| m.hide.tiles.len() * TILE_LEN * 2),
            })
            .sum::<usize>()
            + 64
    }
}

/// Штрих, который ещё рисуется: слой уже показывает его, но отмена пока не записана.
pub struct LiveStroke {
    pub path: Vec<usize>,
    pub stroke: Stroke,
    pub rgb: [u8; 3],
    /// Номер штриха: по нему кадр отличает свой предпросмотр от чужого.
    pub id: u64,
    originals: HashMap<Key, Option<Tile<Px>>>,
}

impl LiveStroke {
    pub fn new(path: Vec<usize>, stroke: Stroke, rgb: [u8; 3]) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self { path, stroke, rgb, id, originals: HashMap::new() }
    }

    /// Плитка слоя до начала штриха (основа для цвета влажного края).
    pub fn original(&self, key: Key) -> Option<&Tile<Px>> {
        self.originals.get(&key).and_then(|o| o.as_ref())
    }
}

/// Что изменилось в документе — для записи процесса (`Document::journal`).
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// У слоя `uid` изменились плитки `keys`.
    Tiles { uid: u64, keys: Vec<Key> },
    /// Слой `uid` целиком (вставлен, маска, кривые): записать заново.
    Layer(u64),
    /// Весь холст (размер, сведение, поворот…): записать всё заново.
    Canvas,
}

/// Показ незавершённого штриха с «влажным краем»: плитки-заместители для одного слоя.
/// Слой в это время хранит краску мазка без фильтра — смешивание идёт как обычно.
pub struct LiveOver {
    pub uid: u64,
    pub tiles: HashMap<Key, Tile<Px>>,
}

/// Поле «线条强化» на видеокарте. Ядро в 1077 точек на пиксель (радиус 18 px) на процессоре
/// стоит 10 мс на плитку — при штрихе это заметная задержка. Шейдер считает то же поле,
/// чтобы плитка под кистью появлялась сразу. `paint-core` не зависит от wgpu: реализацию
/// ставит окно, без неё считается процессор.
/// Запрос поля «линий» для пачки плиток (см. [`LineArtFieldGpu::field_many`]).
pub struct FieldQuery<'a> {
    pub padded: &'a [[f32; 4]],
    pub pw: usize,
    pub ph: usize,
    pub ox: usize,
    pub oy: usize,
    pub w: usize,
    pub h: usize,
    pub thickness: f32,
}

/// Запрос «色差» (хроматической аберрации) для пачки плиток.
pub struct ChromaQuery<'a> {
    pub padded: &'a [[f32; 4]],
    pub pw: usize,
    pub ph: usize,
    pub pad: usize,
    pub key: Key,
    pub canvas: (i32, i32),
    pub paper: [f32; 3],
    pub ca: crate::adjust::ChromaticAberration,
}

/// Запрос поля «Детали» для пачки плиток. Поле хранит яркостные размытия
/// `[micro, clarity, structure, 0]` и не зависит от пяти ползунков коррекции.
pub struct DetailsQuery<'a> {
    pub padded: &'a [f32],
    pub pw: usize,
    pub ph: usize,
    pub pad: usize,
    pub key: Key,
    pub canvas: (i32, i32),
    pub paper: [f32; 3],
}

pub trait LineArtFieldGpu: Send + Sync {
    fn field(&self, padded: &[[f32; 4]], pw: usize, ph: usize, ox: usize, oy: usize, w: usize, h: usize, thickness: f32) -> Option<Vec<f32>>;

    /// Несколько полей за один проход устройства (одна пачка заданий). Порядок ответов —
    /// как в запросах; `None` на месте — это поле посчитать не удалось (считаем процессором).
    fn field_many(&self, qs: &[FieldQuery<'_>]) -> Vec<Option<Vec<f32>>> {
        qs.iter().map(|q| self.field(q.padded, q.pw, q.ph, q.ox, q.oy, q.w, q.h, q.thickness)).collect()
    }

    /// «色差» по готовому полю соседей. По умолчанию — `None`, считается процессором.
    #[allow(clippy::too_many_arguments)]
    fn chromatic(
        &self,
        _padded: &[[f32; 4]],
        _pw: usize,
        _ph: usize,
        _pad: usize,
        _key: Key,
        _canvas: (i32, i32),
        _paper: [f32; 3],
        _ca: &crate::adjust::ChromaticAberration,
    ) -> Option<Vec<[f32; 4]>> {
        None
    }

    /// Несколько «色差» за один проход устройства.
    fn chromatic_many(&self, qs: &[ChromaQuery<'_>]) -> Vec<Option<Vec<[f32; 4]>>> {
        qs.iter()
            .map(|q| self.chromatic(q.padded, q.pw, q.ph, q.pad, q.key, q.canvas, q.paper, &q.ca))
            .collect()
    }

    /// Поле «Детали» по буферу соседей: яркостные размытия `[micro, clarity, structure, 0]`,
    /// не зависящие от параметров слоя. По умолчанию — `None`, считается процессором.
    #[allow(clippy::too_many_arguments)]
    fn details_field(
        &self,
        _luma_plane: &[f32],
        _pw: usize,
        _ph: usize,
        _pad: usize,
        _key: Key,
        _canvas: (i32, i32),
    ) -> Option<Vec<[f32; 4]>> {
        None
    }

    /// Несколько полей «Детали» за один проход устройства.
    fn details_field_many(&self, qs: &[DetailsQuery<'_>]) -> Vec<Option<Vec<[f32; 4]>>> {
        qs.iter()
            .map(|q| self.details_field(q.padded, q.pw, q.ph, q.pad, q.key, q.canvas))
            .collect()
    }
}

static LINE_ART_GPU: std::sync::RwLock<Option<std::sync::Arc<dyn LineArtFieldGpu>>> = std::sync::RwLock::new(None);

/// Сведённая нижняя часть стопки по плитке: «линиям» нужны восемь соседей, а при штрихе
/// меняется только плитка под краской. Ключ — отпечаток содержимого (пиксели, режимы,
/// коррекции, цвет бумаги), поэтому устаревшая запись невозможна.
static LINE_ART_BELOW: std::sync::LazyLock<Sharded<(Key, u64), std::sync::Arc<Vec<[f32; 4]>>>> =
    std::sync::LazyLock::new(|| Sharded::new(1536));
/// Предел числа записей «нижней стопки» (запись — сведение плитки, 64 КБ). Ёмкость с запасом
/// на весь видимый экран при уменьшении, чтобы штрих не вымывал кэш соседей целиком.

fn below_get(key: Key, hash: u64) -> Option<std::sync::Arc<Vec<[f32; 4]>>> {
    LINE_ART_BELOW.get(&(key, hash))
}

fn below_put(key: Key, hash: u64, buf: std::sync::Arc<Vec<[f32; 4]>>) {
    LINE_ART_BELOW.put((key, hash), buf);
}

/// Кто прямо сейчас считает нижнюю стопку для (плитка, отпечаток): соседние плитки
/// запрашивают одни и те же ключи одновременно с разных потоков — считает один, остальные
/// ждут готовое вместо того, чтобы сводить те же 6–8 слоёв параллельно и впустую.
type WaitCell = (std::sync::Mutex<bool>, std::sync::Condvar);
static LINE_ART_PROGRESS: std::sync::LazyLock<Sharded<(Key, u64), std::sync::Arc<WaitCell>>> =
    std::sync::LazyLock::new(|| Sharded::new(1 << 17));

fn below_neighbor<F: FnOnce() -> std::sync::Arc<Vec<[f32; 4]>>>(key: Key, hash: u64, compute: F) -> std::sync::Arc<Vec<[f32; 4]>> {
    if let Some(v) = below_get(key, hash) {
        return v;
    }
    let tag = (key, hash);
    let cell: std::sync::Arc<WaitCell> = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    if LINE_ART_PROGRESS.put_if_absent(tag, cell.clone()) {
        let v = compute();
        below_put(key, hash, v.clone());
        let (m, cv) = &*cell;
        if let Ok(mut done) = m.lock() {
            *done = true;
            cv.notify_all();
        }
        LINE_ART_PROGRESS.remove(&tag);
        return v;
    }
    let Some(existing) = LINE_ART_PROGRESS.get(&tag) else {
        // владелец уже закончил и убрал запись
        if let Some(v) = below_get(key, hash) {
            return v;
        }
        let v = compute();
        below_put(key, hash, v.clone());
        return v;
    };
    let (m, cv) = &*existing;
    let mut done = m.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !*done {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let (g, _) = cv.wait_timeout(done, deadline - now).unwrap_or_else(|e| e.into_inner());
        done = g;
    }
    drop(done);
    if let Some(v) = below_get(key, hash) {
        return v;
    }
    // считающий не донёс результат (паника/таймаут) — считаем сами
    let v = compute();
    below_put(key, hash, v.clone());
    v
}

/// Отметка «эту нижнюю стопку считаю я» из быстрого входа `render_group_over_base`.
/// Снимается в точке записи `below_put` (после неё), а если стопка так и не дошла до
/// слоя «линий» — по выходу из функции (ожидающие тогда просто пересчитают сами).
struct BelowOwner {
    tag: (Key, u64),
    cell: std::sync::Arc<WaitCell>,
    finished: bool,
}

fn finish_wait_cell(tag: (Key, u64), cell: &WaitCell) {
    let (m, cv) = cell;
    if let Ok(mut done) = m.lock() {
        *done = true;
        cv.notify_all();
    }
    LINE_ART_PROGRESS.remove(&tag);
}

impl BelowOwner {
    fn finish(mut self) {
        self.finished = true;
        finish_wait_cell(self.tag, &self.cell);
    }
}

impl Drop for BelowOwner {
    fn drop(&mut self) {
        if !self.finished {
            finish_wait_cell(self.tag, &self.cell);
        }
    }
}

/// Поле «линий» по отпечатку заполнения с запасом: у соседней плитки, которую пересчитали
/// только ради влажного края, содержимое не изменилось — поле берём готовое.
static LINE_ART_FIELDS: std::sync::LazyLock<Sharded<(u64, u32, Key, u64), std::sync::Arc<Vec<f32>>>> =
    std::sync::LazyLock::new(|| Sharded::new(3072));

fn field_get(uid: u64, thickness: f32, key: Key, hash: u64) -> Option<std::sync::Arc<Vec<f32>>> {
    LINE_ART_FIELDS.get(&(uid, thickness.to_bits(), key, hash))
}

fn field_put(uid: u64, thickness: f32, key: Key, hash: u64, field: std::sync::Arc<Vec<f32>>) {
    LINE_ART_FIELDS.put((uid, thickness.to_bits(), key, hash), field);
}

/// Готовый результат «色差» по отпечатку заполнения с запасом и параметрам слоя. Без этого
/// каждая перерисовка плитки (каждый кадр штриха, каждая соседняя плитка «линий») заново
/// гоняла бы синхронный проход по видеокарте; повторные показы берут готовое.
type ChromaKey = (u64, [u32; 5], Key, (i32, i32), [u32; 3], u64);
static CHROMA_ADJUSTED: std::sync::LazyLock<Sharded<ChromaKey, std::sync::Arc<Vec<[f32; 4]>>>> =
    std::sync::LazyLock::new(|| Sharded::new(768));

fn chroma_get(k: &ChromaKey) -> Option<std::sync::Arc<Vec<[f32; 4]>>> {
    CHROMA_ADJUSTED.get(k)
}

fn chroma_put(k: ChromaKey, v: std::sync::Arc<Vec<[f32; 4]>>) {
    CHROMA_ADJUSTED.put(k, v);
}

/// Готовый результат «Детали»: на плитку хранится ПОСЛЕДНИЙ результат с любыми параметрами
/// (слот по uid/плитке/холсту/бумаге). При смене ползунка старый 64-КБ буфер переиспользуется
/// на месте — без аллокаций и страничных отказов на каждый кадр перетаскивания.
type DetailsKey = (u64, [u32; 6], Key, (i32, i32), [u32; 3], u64);
type DetailsSlotKey = (u64, Key, (i32, i32), [u32; 3]);
#[derive(Clone)]
struct DetailsStored {
    key: DetailsKey,
    buf: std::sync::Arc<Vec<[f32; 4]>>,
}
static DETAILS_ADJUSTED: std::sync::LazyLock<Sharded<DetailsSlotKey, DetailsStored>> =
    std::sync::LazyLock::new(|| Sharded::new(768));

fn details_slot_key(k: &DetailsKey) -> DetailsSlotKey {
    (k.0, k.2, k.3, k.4)
}

fn details_get(k: &DetailsKey) -> Option<std::sync::Arc<Vec<[f32; 4]>>> {
    let s = DETAILS_ADJUSTED.get(&details_slot_key(k))?;
    (s.key == *k).then_some(s.buf)
}

fn details_put(k: DetailsKey, v: std::sync::Arc<Vec<[f32; 4]>>) {
    let sk = details_slot_key(&k);
    DETAILS_ADJUSTED.put(sk, DetailsStored { key: k, buf: v });
}

/// Забрать буфер прошлого результата этой плитки под новые параметры (без новой аллокации).
fn details_take_buffer(k: &DetailsKey) -> Vec<[f32; 4]> {
    let sk = details_slot_key(k);
    if let Some(old) = DETAILS_ADJUSTED.get(&sk) {
        DETAILS_ADJUSTED.remove(&sk);
        match std::sync::Arc::try_unwrap(old.buf) {
            Ok(v) => return v,
            Err(arc) => return arc.as_ref().clone(),
        }
    }
    Vec::with_capacity(TILE_LEN)
}

enum DetailsAdjusted {
    Shared(std::sync::Arc<Vec<[f32; 4]>>),
}

impl DetailsAdjusted {
    fn as_slice(&self) -> &[[f32; 4]] {
        match self {
            DetailsAdjusted::Shared(v) => v.as_slice(),
        }
    }
}
/// Поле яркостных размытий «Деталей»: не зависит от пяти ползунков слоя, поэтому переживает
/// их перетаскивание и пересчитывается только при изменении содержимого под слоем.
type DetailsFieldKey = (u64, Key, (i32, i32), [u32; 3], u64);
static DETAILS_FIELDS: std::sync::LazyLock<Sharded<DetailsFieldKey, std::sync::Arc<Vec<[f32; 4]>>>> =
    std::sync::LazyLock::new(|| Sharded::new(1536));

fn details_field_get(uid: u64, key: Key, canvas: (i32, i32), paper: [f32; 3], token: u64) -> Option<std::sync::Arc<Vec<[f32; 4]>>> {
    DETAILS_FIELDS.get(&(uid, key, canvas, paper.map(f32::to_bits), token))
}

fn details_field_put(uid: u64, key: Key, canvas: (i32, i32), paper: [f32; 3], token: u64, field: std::sync::Arc<Vec<[f32; 4]>>) {
    DETAILS_FIELDS.put((uid, key, canvas, paper.map(f32::to_bits), token), field);
}

/// Отпечаток всех плиток, читаемых «Деталями» (плитка и соседи в радиусе запаса). Считается
/// по готовым отпечаткам нижней стопки ДО сборки буфера с запасом: при попадании в кэш поля
/// не нужно ни копировать соседей, ни хэшировать весь буфер.
fn details_content_sig(
    layers: &[Layer],
    index: usize,
    key: Key,
    base: &[[f32; 4]],
    cx: &Rcx,
    over: Option<&LiveOver>,
    pad_px: i32,
) -> Option<u64> {
    let n = (pad_px.max(1) as usize).div_ceil(TILE as usize) as i32;
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    h = hword(h, n as u64 + 1);
    for dy in -n..=n {
        for dx in -n..=n {
            let nk = (key.0 + dx, key.1 + dy);
            let th = cx.below_hash_memo(&layers[..index], nk, base, over)?;
            h = hword(h, th);
            h = hword(h, ((dx as u32 as u64) << 32) | dy as u32 as u64);
        }
    }
    Some(h)
}

/// Кэш, разложенный по корзинам: потоки плиток бьют в него одновременно, и один общий
/// замок (внутри которого ещё и копировалась запись) выстраивал их в очередь.
struct Sharded<K, V> {
    shards: Vec<std::sync::Mutex<ClockMap<K, V>>>,
    per: usize,
}

const SHARDS: usize = 32;

impl<K: std::hash::Hash + Eq + Clone, V: Clone> Sharded<K, V> {
    fn new(cap: usize) -> Self {
        Self { shards: (0..SHARDS).map(|_| std::sync::Mutex::new(ClockMap::new())).collect(), per: (cap / SHARDS).max(4) }
    }
    #[inline]
    fn shard(k: &K) -> usize {
        use std::hash::Hasher;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        k.hash(&mut h);
        (h.finish() as usize) % SHARDS
    }
    fn get(&self, k: &K) -> Option<V> {
        self.shards[Self::shard(k)].lock().ok()?.get(k)
    }
    fn put(&self, k: K, v: V) {
        let s = Self::shard(&k);
        if let Ok(mut m) = self.shards[s].lock() {
            m.put(k, v, self.per);
        }
    }
    /// Вставить, только если ключа ещё нет. `true` — вставили мы (значит, и работа наша).
    fn put_if_absent(&self, k: K, v: V) -> bool {
        let s = Self::shard(&k);
        match self.shards[s].lock() {
            Ok(mut m) => {
                if m.map.contains_key(&k) {
                    return false;
                }
                m.put(k, v, self.per);
                true
            }
            Err(_) => true,
        }
    }
    fn remove(&self, k: &K) {
        if let Ok(mut m) = self.shards[Self::shard(k)].lock() {
            m.map.remove(k);
        }
    }
}

/// Временная диагностика стоимости плитки по участкам (PAINT_TILE_PROF=1).
pub mod prof {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    pub const N: usize = 24;
    pub const NAMES: [&str; N] = [
        "tiles", "total", "stack", "la_total", "la_nb", "la_hash", "la_pad", "la_field", "la_apply", "adj", "ch_total", "ch_nb", "ch_hash", "ch_pad",
        "ch_field", "ch_apply", "rgba", "basecopy", "nb_get", "nb_miss", "nb_copy", "nb_misses", "field_misses", "hpadded",
    ];
    pub static V: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    #[inline(always)]
    pub fn on() -> bool {
        static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("PAINT_TILE_PROF").is_some());
        *ON
    }
    #[inline(always)]
    pub fn add(i: usize, t: std::time::Instant) {
        V[i].fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
    }
    #[inline(always)]
    pub fn add_dur(i: usize, d: std::time::Duration) {
        V[i].fetch_add(d.as_nanos() as u64, Relaxed);
    }
    pub fn dump(reset: bool) -> String {
        let mut s = String::new();
        let tiles = V[0].load(Relaxed).max(1);
        for (i, name) in NAMES.iter().enumerate() {
            let v = V[i].load(Relaxed);
            if i == 0 || i >= 21 {
                s.push_str(&format!("{name}={v} "));
            } else if v > 0 {
                s.push_str(&format!("{name}={:.1}us ", v as f64 / tiles as f64 / 1000.0));
            }
            if reset {
                V[i].store(0, Relaxed);
            }
        }
        s
    }
}

/// HashMap с грубым «часами»: при переполнении выбрасывает четверть самых старых записей,
/// а не весь кэш (иначе на 4K-холсте при уменьшении таблица вымывается каждый кадр).
struct ClockMap<K, V> {
    map: HashMap<K, (u64, V)>,
    clock: u64,
}

impl<K: std::hash::Hash + Eq + Clone, V: Clone> ClockMap<K, V> {
    fn new() -> Self {
        Self { map: HashMap::new(), clock: 0 }
    }
    fn get(&mut self, k: &K) -> Option<V> {
        self.clock = self.clock.wrapping_add(1);
        let c = self.clock;
        let e = self.map.get_mut(k)?;
        e.0 = c;
        Some(e.1.clone())
    }
    fn put(&mut self, k: K, v: V, cap: usize) {
        self.clock = self.clock.wrapping_add(1);
        let c = self.clock;
        self.map.insert(k, (c, v));
        if self.map.len() > cap {
            let mut age: Vec<(u64, K)> = self.map.iter().map(|(k, (c, _))| (*c, k.clone())).collect();
            age.sort_unstable_by_key(|e| e.0);
            let drop = self.map.len().saturating_sub(cap * 7 / 8);
            for (_, k) in age.into_iter().take(drop) {
                self.map.remove(&k);
            }
        }
    }
}

/// Множитель FNV-1a (64 бита).
const HK: u64 = 0x0000_0100_0000_01b3;

#[inline(always)]
fn hword(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(HK)
}

/// Быстрый отпечаток среза: четыре независимые цепочки по 8 байт за шаг (32 байта за
/// итерацию). Прежний вариант звал `#[inline(never)] fn hword` на каждый пиксель — на плитку
/// 32 КБ это сотни тысяч вызовов, из-за них отпечаток соседей занимал больше, чем всё
/// остальное сведение.
#[inline]
fn hbytes(h: u64, b: &[u8]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if b.len() >= 128 && std::is_x86_feature_detected!("avx2") {
        // SAFETY: набор команд проверен выше.
        return unsafe { hbytes_avx2(h, b) };
    }
    hbytes_scalar(h, b)
}

/// Отпечаток на AVX2: 128 байт за итерацию четырьмя независимыми цепочками
/// `acc = (acc ^ блок) * K` по 32-битным долям, в конце доли сворачиваются в 64 бита.
/// До 4–5 раз быстрее скалярного: отпечаток соседей «линий» — это мегабайты на плитку.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn hbytes_avx2(h: u64, b: &[u8]) -> u64 {
    use std::arch::x86_64::*;
    let n = b.len();
    let p = b.as_ptr();
    let k = _mm256_set1_epi32(0x9e37_79b1u32 as i32);
    let a0 = _mm256_setr_epi32(
        h as u32 as i32,
        (h >> 32) as u32 as i32,
        0x27d4_eb2d,
        0x1656_67b1,
        0x9e37_79b9u32 as i32,
        0x85eb_ca6bu32 as i32,
        0x1,
        0x2,
    );
    let mut a0 = a0;
    let mut a1 = _mm256_xor_si256(a0, _mm256_set1_epi32(0x3c6e_f372u32 as i32));
    let mut a2 = _mm256_xor_si256(a0, _mm256_set1_epi32(0x7f4a_7c15u32 as i32));
    let mut a3 = _mm256_xor_si256(a0, _mm256_set1_epi32(0x1ce4_e5b7u32 as i32));
    let mut i = 0usize;
    while i + 128 <= n {
        let v0 = _mm256_loadu_si256(p.add(i) as *const __m256i);
        let v1 = _mm256_loadu_si256(p.add(i + 32) as *const __m256i);
        let v2 = _mm256_loadu_si256(p.add(i + 64) as *const __m256i);
        let v3 = _mm256_loadu_si256(p.add(i + 96) as *const __m256i);
        a0 = _mm256_mullo_epi32(_mm256_xor_si256(a0, v0), k);
        a1 = _mm256_mullo_epi32(_mm256_xor_si256(a1, v1), k);
        a2 = _mm256_mullo_epi32(_mm256_xor_si256(a2, v2), k);
        a3 = _mm256_mullo_epi32(_mm256_xor_si256(a3, v3), k);
        i += 128;
    }
    let s = _mm256_xor_si256(_mm256_xor_si256(a0, a1), _mm256_xor_si256(a2, a3));
    let mut lanes = [0u32; 8];
    _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, s);
    let mut r = h ^ (n as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for v in lanes {
        r = (r ^ v as u64).wrapping_mul(HK);
        r ^= r >> 31;
    }
    for &x in &b[i..] {
        r = hword(r, x as u64);
    }
    r
}

#[inline]
fn hbytes_scalar(h: u64, b: &[u8]) -> u64 {
    let (mut a, mut b2, mut c, mut d) = (h, h.rotate_left(21) ^ 0x9e37_79b9, h.rotate_left(42) ^ 0x51ed_270b, h.rotate_left(63) ^ 0xc2b2_ae3d);
    let mut it = b.chunks_exact(32);
    for ch in &mut it {
        let w = |o: usize| u64::from_le_bytes([ch[o], ch[o + 1], ch[o + 2], ch[o + 3], ch[o + 4], ch[o + 5], ch[o + 6], ch[o + 7]]);
        a = hword(a, w(0));
        b2 = hword(b2, w(8));
        c = hword(c, w(16));
        d = hword(d, w(24));
    }
    let tail = it.remainder();
    let mut r = tail.len() as u64;
    for &x in tail {
        r = hword(r, x as u64);
    }
    b2 = hword(b2, r);
    let x = a ^ b2.rotate_left(13) ^ c.rotate_left(29) ^ d.rotate_left(47);
    let x = x.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^ (x >> 32)
}

#[inline]
fn hpadded(padded: &[[f32; 4]]) -> u64 {
    // SAFETY: [f32; 4] — 16 байт простых данных без указателей; срез байт покрывает весь массив.
    let b = unsafe { std::slice::from_raw_parts(padded.as_ptr() as *const u8, std::mem::size_of_val(padded)) };
    hbytes(0xcbf2_9ce4_8422_2325, b)
}

#[inline]
fn htile(h: u64, t: &[Px]) -> u64 {
    // SAFETY: Px = [u16; 4] — 8 байт простых данных; срез байт покрывает ровно t.len()*8.
    let b = unsafe { std::slice::from_raw_parts(t.as_ptr() as *const u8, std::mem::size_of_val(t)) };
    hbytes(h, b)
}

#[inline]
fn hmask(h: u64, t: &[u16]) -> u64 {
    // SAFETY: u16 — простое число; срез байт покрывает ровно t.len()*2.
    let b = unsafe { std::slice::from_raw_parts(t.as_ptr() as *const u8, std::mem::size_of_val(t)) };
    hbytes(h, b)
}

/// Параметры коррекции, которые `below_hash` умеет описать: без строк и форматирования.
fn hash_adjust(h: u64, a: &crate::adjust::Adjust) -> Option<u64> {
    use crate::adjust::Adjust;
    match a {
        Adjust::CmykScreenPrint(c) => {
            let mut h = hword(h, 1);
            for v in [c.dot_size, c.angle, c.cyan, c.magenta, c.yellow, c.black] {
                h = hword(h, v.to_bits() as u64);
            }
            Some(h)
        }
        Adjust::Halftone(p) => {
            let mut h = hword(h, 2);
            for v in [p.size, p.angle, p.density, p.contrast, p.brightness, p.jitter, p.white, p.black] {
                h = hword(h, v.to_bits() as u64);
            }
            let shape = crate::adjust_fx::HalftoneShape::ALL.iter().position(|s| *s == p.shape)? as u64;
            h = hword(h, shape | (u64::from(p.color) << 8) | (u64::from(p.preserve_white) << 9));
            Some(h)
        }
        Adjust::ColorBalance(c) => {
            let mut h = hword(h, 3);
            for z in [c.shadows, c.midtones, c.highlights] {
                for v in [z.cyan_red, z.magenta_green, z.yellow_blue] {
                    h = hword(h, v as i64 as u64);
                }
            }
            h = hword(h, u64::from(c.preserve_luminosity) | (u64::from(c.tolerance) << 1));
            Some(h)
        }
        Adjust::Details(d) => {
            let mut h = hword(h, 4);
            for v in [d.sharpness, d.clarity, d.dehaze, d.structure, d.center, d.emboss] {
                h = hword(h, v.to_bits() as u64);
            }
            Some(h)
        }
        _ => None,
    }
}

/// Отпечаток того, что лежит ниже слоя «линий» в плитке `key`: пиксели слоёв (и предпросмотра
/// штриха), их режимы и непрозрачность, параметры печатных коррекций, цвет бумаги. `None` —
/// в стопке есть то, что так просто не описать (стили, эффекты, маски, папки, обтравка):
/// такую плитку считаем целиком, без кэша.
fn below_hash(layers: &[Layer], key: Key, base: &[[f32; 4]], over: Option<&LiveOver>) -> Option<u64> {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for v in base[0] {
        h = hword(h, v.to_bits() as u64);
    }
    for l in layers {
        if !l.visible || l.opacity <= 0.0 {
            continue;
        }
        if l.clipping
            || l.children.is_some()
            || l.styles.is_some()
            || l.effect.is_some()
            || l.paper.as_ref().is_some_and(|p| p.enabled)
            || l.vector.is_some()
            || l.scene3d.is_some()
            || l.puppet.is_some()
            || l.anim.is_some()
        {
            return None;
        }
        h = hword(h, l.uid);
        h = hword(h, l.opacity.to_bits() as u64);
        h = hword(h, crate::blend::BlendMode::ALL.iter().position(|m| *m == l.mode)? as u64);
        if let Some(m) = l.mask.as_ref() {
            if let Some(t) = m.hide.tiles.get(&key) {
                h = hmask(h, &t.0);
            }
        }
        match &l.adjust {
            None => {
                if let Some(t) = l.pixels.tiles.get(&key) {
                    h = htile(h, &t.0);
                }
                if let Some(o) = over {
                    if o.uid == l.uid {
                        if let Some(t) = o.tiles.get(&key) {
                            h = htile(h, &t.0);
                        }
                    }
                }
            }
            Some(a) => {
                h = hash_adjust(h, a)?;
            }
        }
    }
    Some(h)
}

/// Подключить поле на видеокарте (`None` — снова считать процессором). Только показ:
/// сведение в файл всегда считает процессор.
pub fn set_line_art_field_gpu(g: Option<std::sync::Arc<dyn LineArtFieldGpu>>) {
    if let Ok(mut slot) = LINE_ART_GPU.write() {
        *slot = g;
    }
}

fn line_art_field_gpu() -> Option<std::sync::Arc<dyn LineArtFieldGpu>> {
    LINE_ART_GPU.read().ok().and_then(|g| g.clone())
}

pub struct Document {
    /// Журнал изменений для записи процесса; `None` — запись не идёт (ничего не копится).
    pub journal: Option<Vec<Change>>,
    pub width: u32,
    pub height: u32,
    /// Слои снизу вверх.
    pub layers: Vec<Layer>,
    /// Цвет фона холста; `None` — прозрачный (следует из `bg_code`, см. `set_background`).
    pub background: Option<[u8; 3]>,
    /// Фон холста, как байт 0x11 заголовка `.sai2` (поле холста +0x249 в SAI 2017): младшие
    /// 4 бита — 0 прозрачный, 1 непрозрачный; старшие — вид. Прозрачный показывается: 0 — светлой
    /// шашкой, 1 — тёмной, 2 — белым, 3 — чёрным, 4 — цветом `bg_color`; непрозрачный: 0 — белый,
    /// 1 — чёрный, 2 — цвет `bg_color` (docs/03-sai2-format.md).
    pub bg_code: u8,
    /// Цвет «Canvas Background Color» (смещение 0x38 заголовка).
    pub bg_color: [u8; 3],
    /// «Layer Effect Color» (0x3C заголовка): `norm`, `vivd`, `deep`, `mult`, `ver1` — хранится как был.
    pub effect_color: [u8; 4],
    /// Таймлайн анимации (`anim.rs`).
    pub timeline: crate::anim::Timeline,
    /// Разрешение печати, как в `.sai2` (0x1C): точек на сантиметр × 65536; 96 dpi по умолчанию.
    pub resolution: u32,
    /// Выделение; пустое — рисовать можно везде.
    pub selection: Selection,
    /// Корень JSON проекта C3 (`.sssp`) без списка слоёв: бумага холста и прочие поля
    /// сохраняются и пишутся обратно при сохранении в `.sssp`.
    pub sssp_root: Option<String>,
    /// Холстовая текстура «小p» (C3 `canvasTexture`): накладывается на итоговое сведение
    /// целиком (все видимые слои, режимы смешивания, коррекции и пустые места). В этом
    /// режиме `Layer.paper` с `color_mode == XiaoP` не применяется попиксельно.
    pub canvas_paper: Option<crate::paper::Paper>,
    undo: Vec<HistoryEntry>,
    /// Сколько шагов записано в историю с начала (метки автодействий).
    pushes: u64,
    redo: Vec<HistoryEntry>,
    /// Плитки-заместители для показа штриха с «влажным краем» (см. [`LiveOver`]).
    live_over: Option<LiveOver>,
    /// uid слоя, который последним изменялся живым штрихом. Нижняя стопка под ним
    /// не меняется от мазка к мазку — кэшируем её отдельно (проверка по отпечатку).
    last_live_uid: Option<u64>,
}

/// Подготовленная (до поля «линий») плитка для двухфазного показа пачки плиток:
/// нижняя стопка сведена, буфер с запасом собран; поле либо уже в кеше, либо ждёт
/// общей пачки заданий видеокарте (`render_tiles_with`).
struct LineArtPrep {
    li: usize,
    uid: u64,
    thickness: f32,
    ph: u64,
    buf: Vec<[f32; 4]>,
    base: Vec<[f32; 4]>,
    field: Option<std::sync::Arc<Vec<f32>>>,
    padded: Option<PadBuf>,
    t_start: std::time::Instant,
}

/// Подготовленная плитка для пачечного показа слоя «色差».
struct ChromaPrep {
    li: usize,
    key: Key,
    ca: crate::adjust::ChromaticAberration,
    ckey: ChromaKey,
    pad: usize,
    pw: usize,
    buf: Vec<[f32; 4]>,
    base: Vec<[f32; 4]>,
    result: Option<std::sync::Arc<Vec<[f32; 4]>>>,
    padded: Option<PadBuf>,
    ring_sig: Option<u64>,
}

struct ChromaSlot {
    key: Key,
    prep: Option<ChromaPrep>,
    out: Option<Vec<u8>>,
}

/// Подготовленная плитка для пачечного показа слоя «Детали».
struct DetailsPrep {
    li: usize,
    key: Key,
    details: crate::adjust::Details,
    ckey: DetailsKey,
    content_token: u64,
    pad: usize,
    pw: usize,
    buf: std::sync::Arc<Vec<[f32; 4]>>,
    base: Vec<[f32; 4]>,
    /// Готовый результат (попадание в кэш по параметрам) — сразу в RGBA.
    result: Option<std::sync::Arc<Vec<[f32; 4]>>>,
    /// Готовое поле яркостных размытий (попадание в кэш поля или результат GPU).
    field: Option<std::sync::Arc<Vec<[f32; 4]>>>,
    /// Плоскость яркости с запасом — вход GPU/CPU поля, пока оно не посчитано.
    padded: Option<Vec<f32>>,
}

struct DetailsSlot {
    key: Key,
    prep: Option<DetailsPrep>,
    out: Option<Vec<u8>>,
}

struct TileSlot {
    key: Key,
    prep: Option<LineArtPrep>,
    out: Option<Vec<u8>>,
}

/// Свести нижнюю стопку плитки: из кеша `LINE_ART_BELOW`, или посчитать самому (заявив
/// права в `LINE_ART_PROGRESS`, чтобы соседи ждали результат, а не считали то же самое),
/// или дождаться соседа, который уже считает эту плитку.
#[allow(clippy::too_many_arguments)]
fn fill_below_for_tile(
    layers: &[Layer],
    index: usize,
    key: Key,
    base: &[[f32; 4]],
    buf: &mut [[f32; 4]],
    cx: &Rcx,
    over: Option<&LiveOver>,
    gpu: Option<&dyn LineArtFieldGpu>,
) {
    let hash = cx.below_hash_memo(&layers[..index], key, base, over);
    if let Some(h) = hash {
        if let Some(cached) = below_get(key, h) {
            if cached.len() == buf.len() {
                buf.copy_from_slice(&cached);
                return;
            }
        }
        let tag = (key, h);
        let cell: std::sync::Arc<WaitCell> = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        if LINE_ART_PROGRESS.put_if_absent(tag, cell.clone()) {
            let owner = BelowOwner { tag, cell, finished: false };
            render_group_over_base(&layers[..index], key, buf, cx, over, Some(base), gpu);
            below_put(key, h, std::sync::Arc::new(buf.to_vec()));
            owner.finish();
            return;
        }
        if let Some(existing) = LINE_ART_PROGRESS.get(&tag) {
            let (m, cv) = &*existing;
            let mut done = m.lock().unwrap_or_else(|e| e.into_inner());
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
            let mut spins = 0u32;
            while !*done {
                if spins < 400 {
                    spins += 1;
                    drop(done);
                    std::hint::spin_loop();
                    done = m.lock().unwrap_or_else(|e| e.into_inner());
                } else {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let (g, _) = cv.wait_timeout(done, deadline - now).unwrap_or_else(|e| e.into_inner());
                    done = g;
                }
            }
            drop(done);
        }
        if let Some(cached) = below_get(key, h) {
            if cached.len() == buf.len() {
                buf.copy_from_slice(&cached);
                return;
            }
        }
    }
    render_group_over_base(&layers[..index], key, buf, cx, over, Some(base), gpu);
}

impl Document {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            journal: None,
            width,
            height,
            layers: vec![Layer::new("Слой 1")],
            background: Some([255, 255, 255]),
            bg_code: 0x01,
            bg_color: [0x80, 0x80, 0x80],
            effect_color: *b"norm",
            timeline: Default::default(),
            resolution: (96.0f64 / 2.54 * 65536.0).round() as u32,
            selection: Selection::default(),
            sssp_root: None,
            canvas_paper: None,
            undo: Vec::new(),
            pushes: 0,
            redo: Vec::new(),
            live_over: None,
            last_live_uid: None,
        }
    }

    /// Копия холста без истории (для записи в фоне).
    pub fn snapshot(&self) -> Document {
        Document {
            journal: None,
            width: self.width,
            height: self.height,
            layers: self.layers.clone(),
            background: self.background,
            bg_code: self.bg_code,
            bg_color: self.bg_color,
            effect_color: self.effect_color,
            timeline: self.timeline.clone(),
            resolution: self.resolution,
            selection: self.selection.clone(),
            sssp_root: self.sssp_root.clone(),
            canvas_paper: self.canvas_paper.clone(),
            undo: Vec::new(),
            pushes: 0,
            redo: Vec::new(),
            live_over: None,
            last_live_uid: self.last_live_uid,
        }
    }

    /// Документ из картинки RGBA по 8 бит (один слой; фон — белый, как у нового холста).
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Self {
        let mut doc = Document::new(width, height);
        for (i, p) in rgba.chunks(4).enumerate() {
            if p[3] > 0 {
                doc.layers[0].pixels.set((i as u32 % width) as i32, (i as u32 / width) as i32, crate::pixel::from_rgba8([p[0], p[1], p[2], p[3]]));
            }
        }
        doc
    }

    pub fn add_layer(&mut self, name: &str) -> usize {
        self.layers.push(Layer::new(name));
        self.layers.len() - 1
    }

    pub fn layer(&self, path: &[usize]) -> Option<&Layer> {
        let (first, rest) = path.split_first()?;
        let mut layer = self.layers.get(*first)?;
        for i in rest {
            layer = layer.children.as_ref()?.get(*i)?;
        }
        Some(layer)
    }

    pub fn layer_mut(&mut self, path: &[usize]) -> Option<&mut Layer> {
        let (first, rest) = path.split_first()?;
        let mut layer = self.layers.get_mut(*first)?;
        for i in rest {
            layer = layer.children.as_mut()?.get_mut(*i)?;
        }
        Some(layer)
    }

    /// Завершает штрих: переносит его на слой и запоминает для отмены.
    pub fn commit_stroke(&mut self, layer: usize, stroke: &Stroke, rgb: [u8; 3]) {
        let bg = self.background;
        let tiles = self.layers[layer].apply_stroke_bg(stroke, rgb, &self.selection, bg);
        self.push(vec![Op::Tiles { path: vec![layer], tiles }]);
    }

    /// Перевести все обычные слои в оттенки серого (SAI 2026: «перевод в оттенки серого» с
    /// предупреждением — цвет не вернуть, кроме отмены). Яркость — как у PSD/Rec. 601. Одна
    /// запись истории.
    pub fn to_grayscale(&mut self) -> Vec<Key> {
        fn paths(layers: &[Layer], prefix: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
            for (i, l) in layers.iter().enumerate() {
                prefix.push(i);
                match &l.children {
                    Some(c) => paths(c, prefix, out),
                    None if l.vector.is_none() && l.scene3d.is_none() => out.push(prefix.clone()),
                    None => {}
                }
                prefix.pop();
            }
        }
        let mut all = Vec::new();
        paths(&self.layers, &mut Vec::new(), &mut all);
        let mut ops = Vec::new();
        let mut keys = Vec::new();
        for path in all {
            let Some(layer) = self.layer_mut(&path) else { continue };
            let mut tiles: TileBackup = Vec::new();
            for (k, t) in layer.pixels.tiles.iter_mut() {
                let before = t.clone();
                let mut changed = false;
                for p in t.0.iter_mut() {
                    let y = ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114 + 500) / 1000).min(p[3] as u32) as u16;
                    if p[0] != y || p[1] != y || p[2] != y {
                        *p = [y, y, y, p[3]];
                        changed = true;
                    }
                }
                if changed {
                    tiles.push((*k, Some(before)));
                    keys.push(*k);
                }
            }
            if !tiles.is_empty() {
                ops.push(Op::Tiles { path, tiles });
            }
        }
        if !ops.is_empty() {
            self.push(ops);
        }
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// Показывает на слое новые отпечатки незавершённого штриха. Возвращает изменившиеся плитки.
    pub fn live_update(&mut self, live: &mut LiveStroke) -> Vec<Key> {
        self.live_paint(live, false)
    }

    /// Забрать из видеопамяти плитки, изменённые отложенными шагами живого штриха
    /// (одно общее ожидание GPU в конце кадра).
    pub fn flush_live_vram(&mut self, live: &mut LiveStroke) -> Vec<Key> {
        let Some(layer) = self.layer_mut(&live.path) else { return Vec::new() };
        live.stroke.vram_flush_live(&mut layer.pixels, &mut live.originals)
    }

    /// Плитка слоя как есть (для подготовки предпросмотра влажного края).
    pub fn layer_tile(&self, path: &[usize], key: Key) -> Option<&Tile<Px>> {
        self.layer(path)?.pixels.tiles.get(&key)
    }

    /// Показ штриха с «влажным краем»: плитки-заместители для слоя `path` (слой при этом хранит
    /// краску мазка без фильтра). `None` — показывать как есть.
    pub fn extend_live_over(&mut self, path: &[usize], tiles: impl IntoIterator<Item = (Key, Tile<Px>)>) {
        let Some(uid) = self.layer(path).map(|l| l.uid) else { return };
        let over = self.live_over.get_or_insert_with(|| LiveOver { uid, tiles: HashMap::new() });
        if over.uid != uid {
            over.uid = uid;
            over.tiles.clear();
        }
        over.tiles.extend(tiles);
    }

    /// Снять показ штриха с влажным краем (после записи в слой или отмены).
    pub fn clear_live_over(&mut self) {
        self.live_over = None;
    }

    fn live_paint(&mut self, live: &mut LiveStroke, finish: bool) -> Vec<Key> {
        if let Some(l) = self.layer(&live.path) {
            self.last_live_uid = Some(l.uid);
        }
        let dbg = crate::debug_timing();
        let t_all = std::time::Instant::now();
        // пока перо не поднято, плитки под ним пересчитываются каждый кадр — «линиям» выгоднее
        // держать прошлое поле, чем ждать восемь соседей
        if live.stroke.is_mixing() {
            // Смешивающая кисть рисует прямо в слой: краска зависит от того, что уже на холсте.
            let sel = std::mem::take(&mut self.selection);
            let bg = self.background;
            let (dw, dh) = (self.width as i32, self.height as i32);
            let Some(layer) = self.layer_mut(&live.path) else {
                self.selection = sel;
                return Vec::new();
            };
            let preserve = layer.preserve_opacity;
            live.stroke.set_bounds(dw, dh);
            let keys = live.stroke.paint_mixed(&mut layer.pixels, live.rgb, preserve, &sel, &mut live.originals, finish, bg);
            self.selection = sel;
            live.stroke.take_touched();
            if dbg {
                eprintln!("live_paint mix total {:.2} ms (keys {})", t_all.elapsed().as_secs_f64() * 1000.0, keys.len());
            }
            return keys;
        }
        // C3 на отпускании пера прогоняет фильтр по **всему** мазку: ветвь `pooled_over`
        // должна пройти по всем плиткам, даже если новых точек не было (иначе штрих
        // останется в предпросмотре и не потемнеет у края).
        let wet_on = live.stroke.params.wet.is_some_and(|w| w.active()) && !live.stroke.params.erase && live.stroke.params.effect.is_none();
        if wet_on && self.selection.mask.tiles.is_empty() {
            live.stroke.set_bounds(self.width as i32, self.height as i32);
            if let Some(layer) = self.layer_mut(&live.path) {
                let preserve = layer.preserve_opacity;
                if let Some(keys) = live.stroke.paint_wet_vram(&mut layer.pixels, live.rgb, preserve, &mut live.originals, finish) {
                    if dbg {
                        eprintln!("live_paint wet-vram total {:.2} ms (keys {})", t_all.elapsed().as_secs_f64() * 1000.0, keys.len());
                    }
                    return keys;
                }
            }
        }
        if !wet_on && self.selection.mask.tiles.is_empty() {
            live.stroke.set_bounds(self.width as i32, self.height as i32);
            if let Some(layer) = self.layer_mut(&live.path) {
                let preserve = layer.preserve_opacity;
                if let Some(keys) = live.stroke.paint_plain_vram(&mut layer.pixels, live.rgb, preserve, &mut live.originals, finish) {
                    if dbg {
                        eprintln!("live_paint plain-vram total {:.2} ms (keys {})", t_all.elapsed().as_secs_f64() * 1000.0, keys.len());
                    }
                    return keys;
                }
            }
        }
        live.stroke.materialize_cpu_wet();
        let touched: Vec<Key> = if finish && wet_on {
            let mut all: HashSet<Key> = live.stroke.mask.tiles.keys().copied().collect();
            all.extend(live.stroke.take_touched());
            all.into_iter().collect()
        } else {
            let keys: Vec<Key> = live.stroke.take_touched().into_iter().collect();
            if wet_on {
                crate::wetedge::with_neighbours(keys, &live.stroke.mask)
            } else {
                keys
            }
        };
        let sel: HashMap<Key, Option<Tile<u16>>> = touched.iter().map(|k| (*k, self.selection.tile(*k))).collect();
        let t_clone = std::time::Instant::now();
        let Some(layer) = self.layer_mut(&live.path) else { return Vec::new() };
        // Плитку возвращаем к исходному виду и накладываем покрытие штриха заново целиком;
        // плитки независимы — у огромных кистей их тысячи, считаются параллельно.
        let mut jobs: Vec<(Key, Option<Tile<Px>>, bool)> = touched
            .iter()
            .map(|key| (*key, live.originals.entry(*key).or_insert_with(|| layer.pixels.tiles.get(key).cloned()).clone(), false))
            .collect();
        let (erase, rgb, preserve, mask, effect) = (live.stroke.params.erase, live.rgb, layer.preserve_opacity, &live.stroke.mask, live.stroke.params.effect);
        // «Влажный край» V1 (C3): считаем по покрытию всего мазка — композитный проход, не по
        // отдельным отпечаткам (ластик и перо эффектов его не получают, как в C3).
        let wet = live.stroke.params.wet.filter(|w| w.active() && !erase && effect.is_none());
        let run = |job: &mut (Key, Option<Tile<Px>>, bool)| {
            let (key, tile, keep) = job;
            // Плитки нет в карте штриха — оставляем в слое то, что уже нарисовано. Писать сюда
            // исходник нельзя: на кадр появлялся бы «чистый» участок прямо посреди мазка.
            let Some(m) = mask.tiles.get(key) else {
                *keep = true;
                return;
            };
            let t = tile.get_or_insert_with(|| Tile::filled(Px::default()));
            match wet {
                // C3 различает ветви: пока перо не поднято — только приподнятая кромка,
                // при отпускании — `pooled_over` (поэтому картинка меняется один раз)
                Some(w) => {
                    let phase = if finish { crate::wetedge::Phase::Commit } else { crate::wetedge::Phase::Preview };
                    crate::layer::mask_into_tile_wet(t, *key, mask, rgb, preserve, sel[key].as_ref(), &w, phase)
                }
                None => crate::layer::mask_into_tile(t, m, erase, rgb, preserve, sel[key].as_ref(), effect),
            }
        };
        let t_paint = std::time::Instant::now();
        if jobs.len() < 32 {
            jobs.iter_mut().for_each(run);
        } else {
            crate::par::for_each(&mut jobs, run);
        }
        if dbg {
            eprintln!(
                "live_paint: tiles={} clone {:.2} ms, mask {:.2} ms, total {:.2} ms",
                jobs.len(),
                (t_paint - t_clone).as_secs_f64() * 1000.0,
                t_paint.elapsed().as_secs_f64() * 1000.0,
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }
        for (key, tile, keep) in jobs {
            if keep {
                continue;
            }
            match tile {
                Some(t) => {
                    layer.pixels.tiles.insert(key, t);
                }
                None => {
                    layer.pixels.tiles.remove(&key);
                }
            }
        }
        touched
    }

    /// Вернуть на процессор показ обычного штриха из видеопамяти (если GPU-показ сняли).
    pub fn flush_plain_preview(&mut self, live: &mut LiveStroke) -> Vec<Key> {
        let Some(layer) = self.layer_mut(&live.path) else { return Vec::new() };
        let preserve = layer.preserve_opacity;
        live.stroke.flush_plain_preview(&mut layer.pixels, preserve)
    }

    /// Вернуть на процессор готовую краску смешивающего живого штриха (GPU-показ сняли).
    pub fn flush_mixed_preview(&mut self, live: &mut LiveStroke) -> Vec<Key> {
        let Some(layer) = self.layer_mut(&live.path) else { return Vec::new() };
        live.stroke.flush_mixed_preview(&mut layer.pixels)
    }

    /// Убрать штрих, который ещё рисуется: плитки слоя — как до него, в историю ничего.
    pub fn live_cancel(&mut self, mut live: LiveStroke) -> Vec<Key> {
        self.live_over = None;
        live.stroke.cancel_vram();
        let Some(layer) = self.layer_mut(&live.path) else { return Vec::new() };
        let keys: Vec<Key> = live.originals.keys().copied().collect();
        for (key, original) in live.originals {
            match original {
                Some(t) => {
                    layer.pixels.tiles.insert(key, t);
                }
                None => {
                    layer.pixels.tiles.remove(&key);
                }
            }
        }
        keys
    }

    /// Перо поднято: записывает штрих в историю.
    pub fn live_finish(&mut self, mut live: LiveStroke) -> Vec<Key> {
        let keys = self.live_paint(&mut live, true);
        self.live_over = None;
        if !live.originals.is_empty() {
            self.push(vec![Op::Tiles { path: live.path, tiles: live.originals.into_iter().collect() }]);
        }
        keys
    }

    /// Записать в журнал то, что сделали шаги `ops`, если запись идёт. `inverse` — это обратные
    /// шаги (история хранит их): `Remove` значит «вставили», `Insert` — «убрали».
    fn journal_ops(&mut self, ops: &[Op], inverse: bool) {
        if self.journal.is_none() {
            return;
        }
        let mut out = Vec::new();
        for op in ops {
            match op {
                Op::Tiles { path, tiles } => {
                    if let Some(l) = self.layer(path) {
                        out.push(Change::Tiles { uid: l.uid, keys: tiles.iter().map(|(k, _)| *k).collect() });
                    }
                }
                Op::TilesPacked { path, packed } => {
                    if let Some(l) = self.layer(path) {
                        out.push(Change::Tiles { uid: l.uid, keys: packed.keys.iter().map(|(k, _)| *k).collect() });
                    }
                }
                Op::TilesOnDisk { path, .. } | Op::Vector { path, .. } | Op::Scene { path, .. } | Op::Anim { path, .. } | Op::Puppet { path, .. } | Op::Mask { path, .. } => {
                    if let Some(l) = self.layer(path) {
                        out.push(Change::Layer(l.uid));
                    }
                }
                Op::Remove { path } if inverse => {
                    if let Some(l) = self.layer(path) {
                        out.push(Change::Layer(l.uid));
                    }
                }
                Op::Insert { path, .. } if !inverse => {
                    if let Some(l) = self.layer(path) {
                        out.push(Change::Layer(l.uid));
                    }
                }
                Op::Canvas { .. } => out.push(Change::Canvas),
                _ => {}
            }
        }
        if let Some(j) = self.journal.as_mut() {
            j.extend(out);
        }
    }

    fn push(&mut self, ops: Vec<Op>) {
        self.journal_ops(&ops, true);
        self.push_raw(ops);
    }

    fn push_raw(&mut self, ops: Vec<Op>) {
        self.pushes += 1;
        self.undo.push(HistoryEntry::new(ops));
        self.redo.clear();
        // как в SAI: не больше 100 шагов
        while self.undo.len() > HISTORY_STEPS {
            self.undo.remove(0);
        }
        // История живёт только в памяти. Синхронная выгрузка старых плиток на диск
        // (`history_disk::spill`) на большом холсте и толстой кисти писáла сотни мегабайт
        // прямо в момент поднятия пера: отсюда рычание диска и подвисание на 1–2 секунды.
        // Вместо этого при переполнении бюджета отпускаем самые старые шаги; отмена
        // последних шагов (то, чем реально пользуются во время рисования) не страдает.
        let budget = crate::history_disk::ram_budget().min(HISTORY_BYTES);
        let mut total: usize = self.undo.iter().map(HistoryEntry::bytes).sum();
        while total > budget && self.undo.len() > 1 {
            total -= self.undo.remove(0).bytes();
        }
    }

    /// Сколько шагов отмены сейчас доступно.
    pub fn undo_steps(&self) -> usize {
        self.undo.len()
    }

    /// Стопка, в которой лежит слой `path`, и его место в ней.
    fn stack_mut(&mut self, path: &[usize]) -> Option<(&mut Vec<Layer>, usize)> {
        let (last, parent) = path.split_last()?;
        let stack = if parent.is_empty() { &mut self.layers } else { self.layer_mut(parent)?.children.as_mut()? };
        Some((stack, *last))
    }

    /// Выполняет шаг; возвращает обратный шаг и плитки, которые надо перерисовать.
    fn apply_op(&mut self, op: Op) -> Option<(Op, Vec<Key>)> {
        match op {
            Op::Tiles { path, tiles } => {
                let keys = tiles.iter().map(|(k, _)| *k).collect();
                let back = self.layer_mut(&path)?.restore(tiles);
                Some((Op::Tiles { path, tiles: back }, keys))
            }
            Op::TilesPacked { path, packed } => {
                let tiles = packed.unpack()?;
                self.apply_op(Op::Tiles { path, tiles })
            }
            Op::TilesOnDisk { path, spill } => {
                let tiles = crate::history_disk::load(&spill)?;
                self.apply_op(Op::Tiles { path, tiles })
            }
            Op::Insert { path, layer } => {
                let keys = layer_keys(&layer);
                let (stack, at) = self.stack_mut(&path)?;
                stack.insert(at.min(stack.len()), *layer);
                Some((Op::Remove { path }, keys))
            }
            Op::Canvas { width, height, layers, selection } => {
                let back = Op::Canvas {
                    width: self.width,
                    height: self.height,
                    layers: std::mem::replace(&mut self.layers, layers),
                    selection: std::mem::replace(&mut self.selection.mask, selection),
                };
                let mut keys: Vec<Key> = Vec::new();
                for (w, h) in [(self.width, self.height), (width, height)] {
                    for ty in 0..(h as i32 + TILE - 1) / TILE {
                        for tx in 0..(w as i32 + TILE - 1) / TILE {
                            keys.push((tx, ty));
                        }
                    }
                }
                self.width = width;
                self.height = height;
                keys.sort_unstable();
                keys.dedup();
                Some((back, keys))
            }
            Op::Vector { path, vector } => {
                let layer = self.layer_mut(&path)?;
                let old = std::mem::replace(&mut layer.vector, vector);
                Some((Op::Vector { path, vector: old }, Vec::new()))
            }
            Op::Scene { path, scene } => {
                let layer = self.layer_mut(&path)?;
                let old = std::mem::replace(&mut layer.scene3d, scene);
                Some((Op::Scene { path, scene: old }, Vec::new()))
            }
            Op::Puppet { path, puppet } => {
                let layer = self.layer_mut(&path)?;
                let old = std::mem::replace(&mut layer.puppet, puppet);
                let keys = layer_keys(layer);
                Some((Op::Puppet { path, puppet: old }, keys))
            }
            Op::Anim { path, anim } => {
                let layer = self.layer_mut(&path)?;
                let old = std::mem::replace(&mut layer.anim, anim);
                let keys = layer_keys(layer);
                Some((Op::Anim { path, anim: old }, keys))
            }
            Op::Mask { path, mask } => {
                let layer = self.layer_mut(&path)?;
                let old = std::mem::replace(&mut layer.mask, mask);
                let mut keys = layer_keys(layer);
                keys.extend(old.iter().chain(layer.mask.iter()).flat_map(|m| m.hide.tiles.keys().copied()));
                keys.sort_unstable();
                keys.dedup();
                Some((Op::Mask { path, mask: old }, keys))
            }
            Op::Selection { mask } => {
                let old = std::mem::replace(&mut self.selection.mask, mask);
                Some((Op::Selection { mask: old }, Vec::new()))
            }
            Op::Remove { path } => {
                let (stack, at) = self.stack_mut(&path)?;
                if at >= stack.len() {
                    return None;
                }
                let layer = stack.remove(at);
                let keys = layer_keys(&layer);
                Some((Op::Insert { path, layer: Box::new(layer) }, keys))
            }
        }
    }

    /// Выполняет шаги по порядку; возвращает обратную запись и изменившиеся плитки.
    fn apply_entry(&mut self, ops: Vec<Op>) -> (Vec<Op>, Vec<Key>) {
        let mut back = Vec::with_capacity(ops.len());
        let mut keys = Vec::new();
        for op in ops {
            if let Some((inv, k)) = self.apply_op(op) {
                // в журнал — по уже применённому шагу (его обратный — `inv`)
                self.journal_ops(std::slice::from_ref(&inv), true);
                back.push(inv);
                keys.extend(k);
            }
        }
        back.reverse();
        (back, keys)
    }

    /// Выполняет действие и записывает его в историю.
    fn perform(&mut self, ops: Vec<Op>) -> Vec<Key> {
        let (back, keys) = self.apply_entry(ops);
        if !back.is_empty() {
            // в журнал уже записано по шагам (apply_entry)
            self.push_raw(back);
        }
        keys
    }

    /// Метка истории: сколько шагов записано с начала (для [`Document::squash_since`]).
    pub fn history_mark(&self) -> u64 {
        self.pushes
    }

    /// Слить шаги истории, записанные после метки `mark`, в один (автодействие отменяется целиком).
    pub fn squash_since(&mut self, mark: u64) {
        let k = (self.pushes.saturating_sub(mark) as usize).min(self.undo.len());
        if k < 2 {
            return;
        }
        let tail = self.undo.split_off(self.undo.len() - k);
        // обратные шаги — от последнего к первому
        let ops: Vec<Op> = tail.into_iter().rev().flat_map(|e| e.0).collect();
        self.undo.push(HistoryEntry::new(ops));
    }

    /// Отменяет последнее действие; возвращает плитки, которые изменились.
    pub fn undo(&mut self) -> Option<Vec<Key>> {
        let HistoryEntry(ops) = self.undo.pop()?;
        let (back, keys) = self.apply_entry(ops);
        self.redo.push(HistoryEntry::new(back));
        Some(keys)
    }

    pub fn redo(&mut self) -> Option<Vec<Key>> {
        let HistoryEntry(ops) = self.redo.pop()?;
        let (back, keys) = self.apply_entry(ops);
        self.undo.push(HistoryEntry::new(back));
        Some(keys)
    }

    /// Вставляет слой на место `path` (с отменой).
    pub fn insert_layer(&mut self, path: &[usize], layer: Layer) -> Vec<Key> {
        self.perform(vec![Op::Insert { path: path.to_vec(), layer: Box::new(layer) }])
    }

    /// Удаляет слой (с отменой).
    /// Удаляет слой (с отменой). Если это был последний слой холста, на его место
    /// вставляется пустой слой: иначе после нажатия на корзину рисовать некуда,
    /// и ни один инструмент не работает (как в SAI, где холст без слоя не остаётся).
    pub fn delete_layer(&mut self, path: &[usize]) -> Vec<Key> {
        let mut ops = self.cel_leaves(path);
        ops.push(Op::Remove { path: path.to_vec() });
        if path.len() == 1 && self.layers.len() == 1 {
            ops.push(Op::Insert { path: vec![0], layer: Box::new(Layer::new("Слой 1")) });
        }
        self.perform(ops)
    }

    /// Слой уходит из папки анимации: его метки становятся пустыми кадрами, иначе таймлайн
    /// показывал бы имя слоя, которого в папке нет (или чужой слой с тем же именем).
    fn cel_leaves(&self, path: &[usize]) -> Vec<Op> {
        let Some((_, parent)) = path.split_last() else { return Vec::new() };
        let (Some(layer), Some(track)) = (self.layer(path), self.layer(parent).and_then(|p| p.anim.as_deref())) else { return Vec::new() };
        if !track.keys.values().any(|v| *v == layer.name) {
            return Vec::new();
        }
        let mut track = track.clone();
        track.rename(&layer.name, "");
        vec![Op::Anim { path: parent.to_vec(), anim: Some(Box::new(track)) }]
    }

    /// Копия слоя над ним (с отменой).
    pub fn duplicate_layer(&mut self, path: &[usize]) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        let mut copy = layer.clone();
        copy.fresh_uid();
        copy.name = format!("{} (копия)", layer.name);
        let mut at = path.to_vec();
        *at.last_mut().unwrap() += 1;
        self.insert_layer(&at, copy)
    }

    /// Очищает обычный слой (с отменой).
    /// Очищает слой; при выделении — только выделенное (как Delete в SAI).
    pub fn clear_layer(&mut self, path: &[usize]) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() || !layer.paintable() {
            return Vec::new();
        }
        let tiles: TileBackup = if self.selection.is_empty() {
            layer.pixels.tiles.keys().map(|k| (*k, None)).collect()
        } else {
            let mut out = Vec::new();
            for (key, tile) in &layer.pixels.tiles {
                let Some(sel) = self.selection.tile(*key) else { continue };
                if sel.0.iter().all(|&v| v == 0) {
                    continue;
                }
                let mut t = tile.clone();
                for (px, &s) in t.0.iter_mut().zip(sel.0.iter()) {
                    let keep = ONE - s as u32;
                    for c in px.iter_mut() {
                        *c = ((*c as u32 * keep + ONE / 2) / ONE) as u16;
                    }
                }
                out.push((*key, Some(t)));
            }
            out
        };
        self.perform(vec![Op::Tiles { path: path.to_vec(), tiles }])
    }

    /// Соединяет область с выделением (`selection::Combine`) — одна запись истории.
    pub fn select(&mut self, area: &MaskMap, mode: Combine) {
        let mut next = self.selection.clone();
        next.combine(area, mode);
        if next != self.selection {
            self.perform(vec![Op::Selection { mask: next.mask }]);
        }
    }

    pub fn select_all(&mut self) {
        let all = Selection::all(self.width, self.height);
        self.select(&all, Combine::Replace);
    }

    pub fn deselect(&mut self) {
        if !self.selection.is_empty() {
            self.perform(vec![Op::Selection { mask: MaskMap::new() }]);
        }
    }

    /// Показ сдвига без записи в историю: пиксели слоя `path` и выделение берутся из исходных
    /// (`original`, `orig_sel`) и сдвигаются на (`dx`, `dy`); маска слоя (`orig_mask` — какой она
    /// была до сдвига) едет вместе с ними. Возвращает плитки для перерисовки.
    pub fn move_preview(&mut self, path: &[usize], original: &ColorMap, orig_mask: Option<&MaskMap>, orig_sel: &Selection, dx: i32, dy: i32) -> Vec<Key> {
        let moved = crate::selection::shift_pixels(original, orig_sel, dx, dy);
        let mask = orig_mask.map(|m| color_as_mask(&crate::selection::shift_pixels(&mask_as_color(m), orig_sel, dx, dy)));
        let new_sel = if orig_sel.mask.tiles.is_empty() { MaskMap::new() } else { crate::selection::shift_mask(&orig_sel.mask, dx, dy) };
        self.selection.mask = new_sel;
        self.replace_preview(path, moved, mask)
    }

    /// Показ трансформации без записи в историю (как `move_preview`): матрица `m` переводит точку
    /// исходного слоя в точку результата.
    pub fn transform_preview(&mut self, path: &[usize], original: &ColorMap, orig_mask: Option<&MaskMap>, orig_sel: &Selection, m: [f64; 6], mode: crate::resample::Mode) -> Vec<Key> {
        self.warp_preview(path, original, orig_mask, orig_sel, crate::selection::Warp::Affine(m), mode)
    }

    /// Как `transform_preview`, но с любым отображением (в том числе перспективой).
    pub fn warp_preview(&mut self, path: &[usize], original: &ColorMap, orig_mask: Option<&MaskMap>, orig_sel: &Selection, warp: crate::selection::Warp, mode: crate::resample::Mode) -> Vec<Key> {
        let (pixels, sel) = crate::selection::warp_pixels(original, orig_sel, warp, mode);
        let mask = orig_mask.map(|m| color_as_mask(&crate::selection::warp_pixels(&mask_as_color(m), orig_sel, warp, mode).0));
        self.selection.mask = sel;
        self.replace_preview(path, pixels, mask)
    }

    /// Показ деформации сеткой (как `warp_preview`).
    pub fn grid_preview(&mut self, path: &[usize], original: &ColorMap, orig_mask: Option<&MaskMap>, orig_sel: &Selection, grid: &crate::gridwarp::GridWarp, mode: crate::resample::Mode) -> Vec<Key> {
        let (pixels, sel) = crate::gridwarp::warp_pixels(original, orig_sel, grid, mode);
        let mask = orig_mask.map(|m| color_as_mask(&crate::gridwarp::warp_pixels(&mask_as_color(m), orig_sel, grid, mode).0));
        self.selection.mask = sel;
        self.replace_preview(path, pixels, mask)
    }

    /// Поставить слою пиксели (и маску, если есть) без записи в историю; плитки для перерисовки.
    fn replace_preview(&mut self, path: &[usize], pixels: ColorMap, mask: Option<MaskMap>) -> Vec<Key> {
        let Some(layer) = self.layer_mut(path) else { return Vec::new() };
        let mut keys: Vec<Key> = layer.pixels.tiles.keys().copied().collect();
        keys.extend(pixels.tiles.keys().copied());
        layer.pixels = pixels;
        if let (Some(new), Some(m)) = (mask, layer.mask.as_mut()) {
            keys.extend(m.hide.tiles.keys().copied());
            keys.extend(new.tiles.keys().copied());
            m.hide = new;
        }
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// Заменить пиксели слоя без записи в историю (показ фильтра); возвращает плитки для перерисовки.
    pub fn set_layer_pixels(&mut self, path: &[usize], pixels: ColorMap) -> Vec<Key> {
        let Some(layer) = self.layer_mut(path) else { return Vec::new() };
        let mut keys: Vec<Key> = layer.pixels.tiles.keys().copied().collect();
        keys.extend(pixels.tiles.keys().copied());
        layer.pixels = pixels;
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// Записать в историю изменения плиток сразу нескольких слоёв одной записью (пластика,
    /// листовая кисть): отмена возвращает всё, что было до правки.
    pub fn commit_tiles_many(&mut self, changes: Vec<(Vec<usize>, Vec<(Key, Option<Tile<Px>>)>)>) {
        let ops: Vec<Op> = changes
            .into_iter()
            .filter(|(_, tiles)| !tiles.is_empty())
            .map(|(path, tiles)| Op::Tiles { path, tiles })
            .collect();
        if !ops.is_empty() {
            self.push(ops);
        }
    }

    /// Закончить сдвиг или трансформацию: одна запись истории, отмена возвращает исходные
    /// пиксели, маску (`orig_mask`, если она двигалась) и выделение.
    pub fn move_commit(&mut self, path: &[usize], original: ColorMap, orig_mask: Option<MaskMap>, orig_sel: Selection) {
        let Some(layer) = self.layer(path) else { return };
        let mask_changed = match (&orig_mask, &layer.mask) {
            (Some(o), Some(m)) => *o != m.hide,
            _ => false,
        };
        if layer.pixels == original && self.selection == orig_sel && !mask_changed {
            return;
        }
        let mut keys: Vec<Key> = layer.pixels.tiles.keys().copied().collect();
        keys.extend(original.tiles.keys().copied());
        keys.sort_unstable();
        keys.dedup();
        let tiles: TileBackup = keys.into_iter().map(|k| (k, original.tiles.get(&k).cloned())).collect();
        let mut ops = vec![Op::Tiles { path: path.to_vec(), tiles }, Op::Selection { mask: orig_sel.mask }];
        if mask_changed {
            let flags = layer.mask.as_ref().map_or([1, 1, 1, 0], |m| m.flags);
            ops.push(Op::Mask { path: path.to_vec(), mask: orig_mask.map(|hide| crate::layer::LayerMask { hide, flags }) });
        }
        self.push(ops);
    }

    /// Маска слоя такой, какая она сейчас (для `move_preview` и `move_commit`).
    pub fn mask_snapshot(&self, path: &[usize]) -> Option<MaskMap> {
        self.layer(path)?.mask.as_ref().map(|m| m.hide.clone())
    }

    /// Сдвиг слоя (или выделенного на нём) на целые пиксели одной записью истории; маска — вместе.
    pub fn move_layer_pixels(&mut self, path: &[usize], dx: i32, dy: i32) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() {
            return Vec::new();
        }
        let original = layer.pixels.clone();
        let mask = self.mask_snapshot(path);
        let orig_sel = self.selection.clone();
        let keys = self.move_preview(path, &original, mask.as_ref(), &orig_sel, dx, dy);
        self.move_commit(path, original, mask, orig_sel);
        keys
    }

    /// Новый холст той же истории: размер, слои (выделение снимается).
    fn replace_canvas(&mut self, width: u32, height: u32, layers: Vec<Layer>) -> Vec<Key> {
        self.perform(vec![Op::Canvas { width, height, layers, selection: MaskMap::new() }])
    }

    /// Отразить холст по горизонтали (`horizontal`) или вертикали.
    pub fn flip_canvas(&mut self, horizontal: bool) -> Vec<Key> {
        let (w, h) = (self.width as i32, self.height as i32);
        let mut layers = self.layers.clone();
        if horizontal {
            crate::canvas_ops::remap_layers(&mut layers, &|x, y| (w - 1 - x, y));
        } else {
            crate::canvas_ops::remap_layers(&mut layers, &|x, y| (x, h - 1 - y));
        }
        self.replace_canvas(self.width, self.height, layers)
    }

    /// Повернуть холст на 90° по часовой (`clockwise`) или против.
    pub fn rotate_canvas(&mut self, clockwise: bool) -> Vec<Key> {
        let (w, h) = (self.width as i32, self.height as i32);
        let mut layers = self.layers.clone();
        if clockwise {
            crate::canvas_ops::remap_layers(&mut layers, &|x, y| (h - 1 - y, x));
        } else {
            crate::canvas_ops::remap_layers(&mut layers, &|x, y| (y, w - 1 - x));
        }
        self.replace_canvas(self.height, self.width, layers)
    }

    /// Новый размер холста; рисунок не масштабируется, а сдвигается по привязке.
    pub fn resize_canvas(&mut self, width: u32, height: u32, anchor: (u8, u8)) -> Vec<Key> {
        let (dx, dy) = crate::canvas_ops::anchor_offset(self.width, self.height, width, height, anchor);
        self.reframe_canvas(width, height, dx, dy)
    }

    /// «Обрезать по выделению» (Trim Canvas by Selection в SAI 2017): холст — прямоугольник
    /// выделения. Без выделения ничего не делает.
    pub fn trim_to_selection(&mut self) -> Vec<Key> {
        let Some((x0, y0, x1, y1)) = self.selection.bounds() else { return Vec::new() };
        let (x0, y0) = (x0.max(0), y0.max(0));
        let (x1, y1) = (x1.min(self.width as i32), y1.min(self.height as i32));
        if x0 >= x1 || y0 >= y1 {
            return Vec::new();
        }
        self.reframe_canvas((x1 - x0) as u32, (y1 - y0) as u32, -x0, -y0)
    }

    /// Новый размер холста, рисунок сдвигается на (dx, dy); вышедшее за холст отбрасывается.
    pub fn reframe_canvas(&mut self, width: u32, height: u32, dx: i32, dy: i32) -> Vec<Key> {
        let mut layers = self.layers.clone();
        crate::canvas_ops::remap_layers(&mut layers, &|x, y| (x + dx, y + dy));
        // всё, что вышло за новый холст, отбрасывается
        let (w, h) = (width as i32, height as i32);
        fn crop(layers: &mut [Layer], w: i32, h: i32) {
            for l in layers {
                match l.children.as_mut() {
                    Some(ch) => crop(ch, w, h),
                    None => {
                        let keys: Vec<Key> = l.pixels.tiles.keys().copied().collect();
                        for k in keys {
                            let t = l.pixels.tile_mut(k);
                            for (i, p) in t.0.iter_mut().enumerate() {
                                let (x, y) = (k.0 * TILE + i as i32 % TILE, k.1 * TILE + i as i32 / TILE);
                                if x < 0 || y < 0 || x >= w || y >= h {
                                    *p = [0; 4];
                                }
                            }
                        }
                        l.pixels.tiles.retain(|_, t| t.0.iter().any(|p| p[3] != 0));
                        if let Some(m) = l.mask.as_mut() {
                            let keys: Vec<Key> = m.hide.tiles.keys().copied().collect();
                            for k in keys {
                                let t = m.hide.tile_mut(k);
                                for (i, v) in t.0.iter_mut().enumerate() {
                                    let (x, y) = (k.0 * TILE + i as i32 % TILE, k.1 * TILE + i as i32 / TILE);
                                    if x < 0 || y < 0 || x >= w || y >= h {
                                        *v = 0;
                                    }
                                }
                            }
                            m.hide.tiles.retain(|_, t| t.0.iter().any(|&v| v != 0));
                        }
                    }
                }
            }
        }
        crop(&mut layers, w, h);
        self.replace_canvas(width, height, layers)
    }

    /// Новое разрешение холста: все слои пересэмплируются способом `mode`.
    pub fn resample_canvas(&mut self, width: u32, height: u32, mode: crate::resample::Mode) -> Vec<Key> {
        let mut layers = self.layers.clone();
        crate::canvas_ops::resample_layers(&mut layers, self.width, self.height, width, height, mode);
        self.replace_canvas(width, height, layers)
    }

    /// Повернуть слой на 90° (`cw` — по часовой) вокруг середины его рисунка, как «Rotate Layer
    /// 90deg.» SAI 2017 (с выделением — выделенное, вокруг его середины). Середина — целая точка,
    /// чтобы пиксели легли на сетку.
    pub fn rotate_layer(&mut self, path: &[usize], cw: bool) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() {
            return Vec::new();
        }
        let sel = self.selection.clone();
        let bounds = if sel.mask.tiles.is_empty() { crate::selection::content_bounds(&layer.pixels) } else { sel.bounds() };
        let Some((x0, y0, x1, y1)) = bounds else { return Vec::new() };
        let (cx, cy) = (((x0 + x1) / 2) as f64, ((y0 + y1) / 2) as f64);
        // по часовой (y вниз): (dx, dy) → (−dy, dx)
        let m = if cw { [0.0, -1.0, cx + cy, 1.0, 0.0, cy - cx] } else { [0.0, 1.0, cx - cy, -1.0, 0.0, cx + cy] };
        let original = layer.pixels.clone();
        let mask = self.mask_snapshot(path);
        let keys = self.transform_preview(path, &original, mask.as_ref(), &sel, m, crate::resample::Mode::Nearest);
        self.move_commit(path, original, mask, sel);
        keys
    }

    /// «Слить видимые» (Merge Visible Layers в SAI 2017): видимые слои верхнего уровня сводятся в
    /// новый слой `name` на месте самого верхнего из них; скрытые остаются. Возвращает его номер.
    pub fn merge_visible(&mut self, name: &str) -> Option<(usize, Vec<Key>)> {
        let top = self.layers.iter().rposition(|l| l.visible)?;
        let mut merged = Layer::new(name);
        let (tw, th) = ((self.width as i32 + TILE - 1) / TILE, (self.height as i32 + TILE - 1) / TILE);
        for ty in 0..th {
            for tx in 0..tw {
                let mut buf = vec![[0f32; 4]; TILE_LEN];
                render_group(&self.layers, (tx, ty), &mut buf, &self.rcx());
                if buf.iter().any(|p| p[3] > 0.0) {
                    merged.pixels.tiles.insert((tx, ty), Tile(buf.iter().map(|p| from_f32(*p)).collect()));
                }
            }
        }
        let mut layers = Vec::new();
        let mut index = 0;
        for (i, l) in self.layers.iter().enumerate() {
            if !l.visible {
                layers.push(l.clone());
            }
            if i == top {
                index = layers.len();
                layers.push(merged.clone());
            }
        }
        let selection = self.selection.mask.clone();
        let keys = self.perform(vec![Op::Canvas { width: self.width, height: self.height, layers, selection }]);
        Some((index, keys))
    }

    /// Отразить слой `path` (с выделением — только выделенное, вокруг его середины).
    pub fn flip_layer(&mut self, path: &[usize], horizontal: bool) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() {
            return Vec::new();
        }
        let sel = self.selection.clone();
        let (x0, y0, x1, y1) = if sel.mask.tiles.is_empty() {
            (0, 0, self.width as i32, self.height as i32)
        } else {
            sel.bounds().unwrap_or((0, 0, self.width as i32, self.height as i32))
        };
        let m = if horizontal {
            [-1.0, 0.0, (x0 + x1) as f64, 0.0, 1.0, 0.0]
        } else {
            [1.0, 0.0, 0.0, 0.0, -1.0, (y0 + y1) as f64]
        };
        let original = layer.pixels.clone();
        let mask = self.mask_snapshot(path);
        let keys = self.transform_preview(path, &original, mask.as_ref(), &sel, m, crate::resample::Mode::Nearest);
        self.move_commit(path, original, mask, sel);
        keys
    }

    /// «Обводка» слоя, как в SAI 2017 (сверено с живой SAI, docs/31-gradient-selection.md):
    /// основной цвет поверх слоя с долей «расширенная на `outside` непрозрачность минус суженная на
    /// `inside`». Снаружи — (N, 0), внутри — (0, N), по центру — (⌊N/2⌋, ⌈N/2⌉). `canvas_edges` —
    /// «Apply to Canvas Edges too»: за краем холста прозрачно, иначе непрозрачно (у края нет обводки).
    pub fn outline(&mut self, path: &[usize], outside: u32, inside: u32, canvas_edges: bool, rgb: [u8; 3]) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() || !layer.paintable() {
            return Vec::new();
        }
        let tiles: TileBackup = self.outline_tiles(&layer.pixels, layer.preserve_opacity, outside, inside, canvas_edges, rgb).into_iter().map(|(k, t)| (k, Some(t))).collect();
        let keys = tiles.iter().map(|(k, _)| *k).collect();
        if !tiles.is_empty() {
            self.perform(vec![Op::Tiles { path: path.to_vec(), tiles }]);
        }
        keys
    }

    /// Плитки слоя `src` после обводки (для предпросмотра и для `outline`).
    pub fn outline_tiles(&self, src: &ColorMap, preserve: bool, outside: u32, inside: u32, canvas_edges: bool, rgb: [u8; 3]) -> Vec<(Key, Tile<Px>)> {
        let Some((cx0, cy0, cx1, cy1)) = crate::selection::content_bounds(src) else { return Vec::new() };
        let pad = outside as i32 + 1;
        let (x0, y0) = ((cx0 - pad).max(0), (cy0 - pad).max(0));
        let (x1, y1) = ((cx1 + pad).min(self.width as i32), (cy1 + pad).min(self.height as i32));
        if x0 >= x1 || y0 >= y1 {
            return Vec::new();
        }
        let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let alpha: Vec<u16> = (0..bw * bh).map(|i| src.get(x0 + (i % bw) as i32, y0 + (i / bw) as i32)[3]).collect();
        let grown = crate::selection::morph(alpha.clone(), bw, bh, outside, true, 0);
        // за краем карты, но внутри холста — пустой запас (pad), так что `edge` действует только у края холста
        let edge = if canvas_edges { 0 } else { ONE as u16 };
        let shrunk = crate::selection::morph(alpha, bw, bh, inside, false, edge);
        let mut tiles: std::collections::HashMap<Key, Tile<Px>> = std::collections::HashMap::new();
        for (i, (&g, &s)) in grown.iter().zip(&shrunk).enumerate() {
            let band = g.saturating_sub(s) as u32;
            if band == 0 {
                continue;
            }
            let (x, y) = (x0 + (i % bw) as i32, y0 + (i / bw) as i32);
            let m = (band * self.selection.amount(x, y) + ONE / 2) / ONE;
            if m == 0 {
                continue;
            }
            let key = crate::tile::key_of(x, y);
            let t = tiles.entry(key).or_insert_with(|| src.tiles.get(&key).cloned().unwrap_or_else(|| Tile::filled([0; 4])));
            let j = crate::tile::index_of(x, y);
            t.0[j] = blend_paint(t.0[j], rgb, m, preserve);
        }
        tiles.into_iter().collect()
    }

    /// Залить слой цветом `rgb` в пределах `area` (доля 0..=ONE) и выделения — одна запись истории.
    /// С «сохранять непрозрачность» меняется только цвет.
    pub fn fill(&mut self, path: &[usize], area: &MaskMap, rgb: [u8; 3]) -> Vec<Key> {
        self.fill_with(path, area, rgb, true)
    }

    /// То же; `clip` — только в пределах выделения (иначе выделение не учитывается).
    pub fn fill_with(&mut self, path: &[usize], area: &MaskMap, rgb: [u8; 3], clip: bool) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() || !layer.paintable() {
            return Vec::new();
        }
        let mut tiles: TileBackup = Vec::new();
        for (key, a) in &area.tiles {
            let sel = if clip { self.selection.tile(*key) } else { None };
            let mut t = layer.pixels.tiles.get(key).cloned().unwrap_or_else(|| Tile::filled([0; 4]));
            let mut any = false;
            for (i, px) in t.0.iter_mut().enumerate() {
                let m = match &sel {
                    Some(s) => crate::selection::limit(a.0[i] as u32, s.0[i]),
                    None => a.0[i] as u32,
                };
                if m == 0 {
                    continue;
                }
                any = true;
                *px = blend_paint(*px, rgb, m, layer.preserve_opacity);
            }
            if any {
                tiles.push((*key, Some(t)));
            }
        }
        let keys = tiles.iter().map(|(k, _)| *k).collect();
        if !tiles.is_empty() {
            self.perform(vec![Op::Tiles { path: path.to_vec(), tiles }]);
        }
        keys
    }

    /// Заливка с произвольной непрозрачностью и стиранием (для «Обхвата и заливки»).
    /// `area` — покрытие 0..=ONE; `opacity` умножает его; `erase` вычитает из альфы.
    /// Запись покрытия 0..255 напрямую в плитки слоя (без промежуточной MaskMap).
    pub fn fill_coverage_ex(
        &mut self,
        path: &[usize],
        rect_x: i32,
        rect_y: i32,
        rect_w: usize,
        rect_h: usize,
        coverage: &[u8],
        rgb: [u8; 3],
        clip: bool,
        erase: bool,
        opacity: f32,
    ) -> Vec<Key> {
        let op = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 };
        if op <= 0.0 || rect_w == 0 || rect_h == 0 || coverage.len() != rect_w * rect_h {
            return Vec::new();
        }
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() || !layer.paintable() {
            return Vec::new();
        }
        let preserve = layer.preserve_opacity;
        if erase && preserve {
            return Vec::new();
        }
        let sel_active = clip && !self.selection.mask.tiles.is_empty();
        let sel_tiles = &self.selection.mask.tiles;
        let layer_tiles = &layer.pixels.tiles;
        let color_rgb: [u32; 3] = [
            (rgb[0] as u32 * ONE + 127) / 255,
            (rgb[1] as u32 * ONE + 127) / 255,
            (rgb[2] as u32 * ONE + 127) / 255,
        ];
        let full_px: Px = [color_rgb[0] as u16, color_rgb[1] as u16, color_rgb[2] as u16, ONE as u16];
        let fast_path = !sel_active && !erase && !preserve && op == 1.0;
        let (kx0, ky0) = crate::tile::key_of(rect_x, rect_y);
        let (kx1, ky1) = crate::tile::key_of(rect_x + rect_w as i32 - 1, rect_y + rect_h as i32 - 1);
        let tw = (kx1 - kx0 + 1) as usize;
        let th = (ky1 - ky0 + 1) as usize;
        let changed: Vec<Option<(Key, Tile<Px>)>> = crate::par::collect(tw * th, |ti| {
            let kx = kx0 + (ti % tw) as i32;
            let ky = ky0 + (ti / tw) as i32;
            let key = (kx, ky);
            let sel = if sel_active {
                match sel_tiles.get(&key) {
                    Some(s) => Some(s),
                    None => return None,
                }
            } else {
                None
            };
            let tx = kx * TILE as i32;
            let ty = ky * TILE as i32;
            let xs = rect_x.max(tx);
            let xe = (rect_x + rect_w as i32).min(tx + TILE as i32);
            let ys = rect_y.max(ty);
            let ye = (rect_y + rect_h as i32).min(ty + TILE as i32);
            if xs >= xe || ys >= ye {
                return None;
            }
            let compact = layer_tiles.get(&key).is_none()
                && fast_path
                && xs == tx
                && xe == tx + TILE
                && ys == ty
                && ye == ty + TILE;
            if compact {
                let mut all255 = true;
                'rows: for gy in ys..ye {
                    let cov_row = &coverage[(gy - rect_y) as usize * rect_w + (xs - rect_x) as usize..][..TILE as usize];
                    let mut k = 0usize;
                    while k + 8 <= TILE as usize {
                        if u64::from_le_bytes(cov_row[k..k + 8].try_into().unwrap()) != u64::MAX {
                            all255 = false;
                            break 'rows;
                        }
                        k += 8;
                    }
                    while k < TILE as usize {
                        if cov_row[k] != 255 {
                            all255 = false;
                            break 'rows;
                        }
                        k += 1;
                    }
                }
                if all255 {
                    return Some((key, Tile::filled(full_px)));
                }
            }
            let mut has_cov = false;
            'scan: for gy in ys..ye {
                let cov_row = &coverage[(gy - rect_y) as usize * rect_w + (xs - rect_x) as usize..][..(xe - xs) as usize];
                for &cov in cov_row {
                    if cov != 0 {
                        has_cov = true;
                        break 'scan;
                    }
                }
            }
            if !has_cov {
                return None;
            }
            let mut t = layer_tiles.get(&key).cloned().unwrap_or_else(|| Tile::filled([0u16; 4]));
            let mut any = false;
            for gy in ys..ye {
                let cov_row = &coverage[(gy - rect_y) as usize * rect_w + (xs - rect_x) as usize..][..(xe - xs) as usize];
                let dst_row = ((gy - ty) * TILE + (xs - tx)) as usize;
                for (i, &cov) in cov_row.iter().enumerate() {
                    if cov == 0 {
                        continue;
                    }
                    let idx = dst_row + i;
                    if fast_path {
                        if cov == 255 {
                            t.0[idx] = full_px;
                            any = true;
                            continue;
                        }
                        let m = (((cov as u32 * ONE + 127) / 255).min(ONE)) as u32;
                        if m == 0 {
                            continue;
                        }
                        any = true;
                        let px = &mut t.0[idx];
                        let inv = ONE - m;
                        px[0] = ((color_rgb[0] * m + px[0] as u32 * inv + ONE / 2) / ONE) as u16;
                        px[1] = ((color_rgb[1] * m + px[1] as u32 * inv + ONE / 2) / ONE) as u16;
                        px[2] = ((color_rgb[2] * m + px[2] as u32 * inv + ONE / 2) / ONE) as u16;
                        px[3] = (m + (px[3] as u32 * inv + ONE / 2) / ONE).min(ONE) as u16;
                        continue;
                    }
                    let base = (((cov as u32 * ONE + 127) / 255).min(ONE)) as u16;
                    let m = match sel {
                        Some(s) => crate::selection::limit(base as u32, s.0[idx]),
                        None => base as u32,
                    };
                    if m == 0 {
                        continue;
                    }
                    let m = if op < 1.0 { ((m as f32) * op).round().min(ONE as f32) as u32 } else { m };
                    if m == 0 {
                        continue;
                    }
                    any = true;
                    let px = &mut t.0[idx];
                    if erase {
                        let inv = ONE - m;
                        for c in px.iter_mut() {
                            *c = ((*c as u32 * inv + ONE / 2) / ONE) as u16;
                        }
                    } else {
                        *px = blend_paint(*px, rgb, m, preserve);
                    }
                }
            }
            any.then_some((key, t))
        });
        let mut tiles: Vec<(Key, Option<Tile<Px>>)> = Vec::with_capacity(changed.len());
        for c in changed.into_iter().flatten() {
            tiles.push((c.0, Some(c.1)));
        }
        if tiles.is_empty() {
            return Vec::new();
        }
        let keys = tiles.iter().map(|(k, _)| *k).collect();
        self.perform(vec![Op::Tiles { path: path.to_vec(), tiles }]);
        keys
    }

    /// Записать заливку, считая сглаженное покрытие прямо из маски и барьера на плитках
    /// (без отдельного массива покрытия 0..255).
    pub fn fill_computed_ex(
        &mut self,
        path: &[usize],
        rect_x: i32,
        rect_y: i32,
        rect_w: usize,
        rect_h: usize,
        mask: crate::enclose_fill::MaskView<'_>,
        barrier: &[u8],
        softness: &[u8],
        rgb: [u8; 3],
        clip: bool,
        erase: bool,
        opacity: f32,
        anti_alias: bool,
    ) -> Vec<Key> {
        let op = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 };
        let n = rect_w * rect_h;
        if op <= 0.0 || rect_w == 0 || rect_h == 0 || !mask.valid(rect_w, rect_h) || barrier.len() != n {
            return Vec::new();
        }
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() || !layer.paintable() {
            return Vec::new();
        }
        let preserve = layer.preserve_opacity;
        if erase && preserve {
            return Vec::new();
        }
        let sel_active = clip && !self.selection.mask.tiles.is_empty();
        let sel_tiles = &self.selection.mask.tiles;
        let layer_tiles = &layer.pixels.tiles;
        let color_rgb: [u32; 3] = [
            (rgb[0] as u32 * ONE + 127) / 255,
            (rgb[1] as u32 * ONE + 127) / 255,
            (rgb[2] as u32 * ONE + 127) / 255,
        ];
        let full_px: Px = [color_rgb[0] as u16, color_rgb[1] as u16, color_rgb[2] as u16, ONE as u16];
        let fast_path = !sel_active && !erase && !preserve && op == 1.0;
        let has_soft = anti_alias && softness.len() == n;
        let (kx0, ky0) = crate::tile::key_of(rect_x, rect_y);
        let (kx1, ky1) = crate::tile::key_of(rect_x + rect_w as i32 - 1, rect_y + rect_h as i32 - 1);
        let tw = (kx1 - kx0 + 1) as usize;
        let th = (ky1 - ky0 + 1) as usize;
        let changed: Vec<Option<(Key, Tile<Px>)>> = crate::par::collect(tw * th, |ti| {
            let kx = kx0 + (ti % tw) as i32;
            let ky = ky0 + (ti / tw) as i32;
            let key = (kx, ky);
            let tx = kx * TILE;
            let ty = ky * TILE;
            let xs = rect_x.max(tx);
            let xe = (rect_x + rect_w as i32).min(tx + TILE);
            let ys = rect_y.max(ty);
            let ye = (rect_y + rect_h as i32).min(ty + TILE);
            if xs >= xe || ys >= ye {
                return None;
            }
            let full_tile = fast_path && xs == tx && xe == tx + TILE && ys == ty && ye == ty + TILE;
            if full_tile {
                let mut all_one = true;
                let xl = (xs - rect_x) as usize;
                for ly in 0..TILE as usize {
                    if !mask.row_all_one((ys - rect_y) as usize + ly, xl, TILE as usize) {
                        all_one = false;
                        break;
                    }
                }
                if all_one {
                    return Some((key, Tile::filled(full_px)));
                }
            }
            let mut has_any = false;
            'scan: for gy in ys..ye {
                let ly = (gy - rect_y) as usize;
                let xl = (xs - rect_x) as usize;
                let len = (xe - xs) as usize;
                if mask.row_has_any(ly, xl, len) {
                    has_any = true;
                    break 'scan;
                }
                let start = ly * rect_w + xl;
                let brow = &barrier[start..start + len];
                let mut k = 0usize;
                while k + 8 <= len {
                    if u64::from_le_bytes(brow[k..k + 8].try_into().unwrap()) != 0 {
                        has_any = true;
                        break 'scan;
                    }
                    k += 8;
                }
                if brow[k..].iter().any(|&v| v != 0) {
                    has_any = true;
                    break 'scan;
                }
            }
            if !has_any {
                return None;
            }
            let sel = if sel_active {
                match sel_tiles.get(&key) {
                    Some(s) => Some(s),
                    None => return None,
                }
            } else {
                None
            };
            let mut t = layer_tiles.get(&key).cloned().unwrap_or_else(|| Tile::filled([0u16; 4]));
            let mut any = false;
            for gy in ys..ye {
                let ly = (gy - rect_y) as usize;
                let has_up = ly > 0;
                let has_dn = ly + 1 < rect_h;
                let row_base = ly * rect_w;
                let dst_row = ((gy - ty) * TILE + (xs - tx)) as usize;
                for gx in xs..xe {
                    let lx = (gx - rect_x) as usize;
                    let i = row_base + lx;
                    let cov = if mask.get(ly, lx) {
                        255u8
                    } else if anti_alias && barrier[i] != 0 {
                        let has_l = lx > 0;
                        let has_r = lx + 1 < rect_w;
                        let mut n4 = 0u32;
                        if has_l && mask.get(ly, lx - 1) {
                            n4 += 1;
                        }
                        if has_r && mask.get(ly, lx + 1) {
                            n4 += 1;
                        }
                        if has_up && mask.get(ly - 1, lx) {
                            n4 += 1;
                        }
                        if has_dn && mask.get(ly + 1, lx) {
                            n4 += 1;
                        }
                        if n4 == 0 {
                            0u8
                        } else {
                            let mut nd = 0u32;
                            if has_up && has_l && mask.get(ly - 1, lx - 1) {
                                nd += 1;
                            }
                            if has_up && has_r && mask.get(ly - 1, lx + 1) {
                                nd += 1;
                            }
                            if has_dn && has_l && mask.get(ly + 1, lx - 1) {
                                nd += 1;
                            }
                            if has_dn && has_r && mask.get(ly + 1, lx + 1) {
                                nd += 1;
                            }
                            let geom = ((n4 * 2 + nd) * 255 + 8) / 16;
                            let geom = geom.min(210) as u8;
                            let tol = if has_soft { softness[i] } else { 0 };
                            geom.max(tol)
                        }
                    } else {
                        0u8
                    };
                    if cov == 0 {
                        continue;
                    }
                    let idx = dst_row + (gx - xs) as usize;
                    if fast_path {
                        if cov == 255 {
                            t.0[idx] = full_px;
                            any = true;
                            continue;
                        }
                        let m = (((cov as u32 * ONE + 127) / 255).min(ONE)) as u32;
                        if m == 0 {
                            continue;
                        }
                        any = true;
                        let px = &mut t.0[idx];
                        let inv = ONE - m;
                        px[0] = ((color_rgb[0] * m + px[0] as u32 * inv + ONE / 2) / ONE) as u16;
                        px[1] = ((color_rgb[1] * m + px[1] as u32 * inv + ONE / 2) / ONE) as u16;
                        px[2] = ((color_rgb[2] * m + px[2] as u32 * inv + ONE / 2) / ONE) as u16;
                        px[3] = (m + (px[3] as u32 * inv + ONE / 2) / ONE).min(ONE) as u16;
                        continue;
                    }
                    let base = (((cov as u32 * ONE + 127) / 255).min(ONE)) as u16;
                    let m = match sel {
                        Some(s) => crate::selection::limit(base as u32, s.0[idx]),
                        None => base as u32,
                    };
                    if m == 0 {
                        continue;
                    }
                    let m = if op < 1.0 { ((m as f32) * op).round().min(ONE as f32) as u32 } else { m };
                    if m == 0 {
                        continue;
                    }
                    any = true;
                    let px = &mut t.0[idx];
                    if erase {
                        let inv = ONE - m;
                        for c in px.iter_mut() {
                            *c = ((*c as u32 * inv + ONE / 2) / ONE) as u16;
                        }
                    } else {
                        *px = blend_paint(*px, rgb, m, preserve);
                    }
                }
            }
            any.then_some((key, t))
        });
        let mut tiles: Vec<(Key, Option<Tile<Px>>)> = Vec::with_capacity(changed.len());
        for c in changed.into_iter().flatten() {
            tiles.push((c.0, Some(c.1)));
        }
        if tiles.is_empty() {
            return Vec::new();
        }
        let keys = tiles.iter().map(|(k, _)| *k).collect();
        self.perform(vec![Op::Tiles { path: path.to_vec(), tiles }]);
        keys
    }

    pub fn fill_mask_ex(&mut self, path: &[usize], area: &MaskMap, rgb: [u8; 3], clip: bool, erase: bool, opacity: f32) -> Vec<Key> {
        let op = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 };
        if op <= 0.0 {
            return Vec::new();
        }
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() || !layer.paintable() {
            return Vec::new();
        }
        let preserve = layer.preserve_opacity;
        let mut tiles: TileBackup = Vec::new();
        for (key, a) in &area.tiles {
            let sel = if clip { self.selection.tile(*key) } else { None };
            let mut t = self.document_layer_tile(path, *key);
            let mut any = false;
            for (i, px) in t.0.iter_mut().enumerate() {
                let m = match &sel {
                    Some(s) => crate::selection::limit(a.0[i] as u32, s.0[i]),
                    None => a.0[i] as u32,
                };
                if m == 0 {
                    continue;
                }
                let m = if op < 1.0 { ((m as f32) * op).round().min(ONE as f32) as u32 } else { m };
                if m == 0 {
                    continue;
                }
                any = true;
                if erase {
                    let inv = ONE - m;
                    for c in px.iter_mut() {
                        *c = ((*c as u32 * inv + ONE / 2) / ONE) as u16;
                    }
                } else {
                    *px = blend_paint(*px, rgb, m, preserve);
                }
            }
            if any {
                tiles.push((*key, Some(t)));
            }
        }
        let keys = tiles.iter().map(|(k, _)| *k).collect();
        if !tiles.is_empty() {
            self.perform(vec![Op::Tiles { path: path.to_vec(), tiles }]);
        }
        keys
    }

    fn document_layer_tile(&self, path: &[usize], key: Key) -> Tile<Px> {
        self.layer(path)
            .and_then(|l| l.pixels.tiles.get(&key).cloned())
            .unwrap_or_else(|| Tile::filled([0; 4]))
    }

    /// Показ заливки без записи в историю: плитки слоя меняются, как при `fill_with`, а в
    /// `originals` копятся плитки, какими они были до показа (чтобы вернуть их и повторить).
    pub fn fill_preview(&mut self, path: &[usize], area: &MaskMap, rgb: [u8; 3], clip: bool, originals: &mut HashMap<Key, Option<Tile<Px>>>) -> Vec<Key> {
        let sel: HashMap<Key, Option<Tile<u16>>> = if clip { area.tiles.keys().map(|k| (*k, self.selection.tile(*k))).collect() } else { HashMap::new() };
        let Some(layer) = self.layer_mut(path) else { return Vec::new() };
        if layer.children.is_some() || !layer.paintable() {
            return Vec::new();
        }
        let preserve = layer.preserve_opacity;
        let mut keys = Vec::new();
        for (key, a) in &area.tiles {
            if !originals.contains_key(key) {
                originals.insert(*key, layer.pixels.tiles.get(key).cloned());
            }
            let s = sel.get(key).and_then(|s| s.as_ref());
            let mut t = layer.pixels.tiles.get(key).cloned().unwrap_or_else(|| Tile::filled([0; 4]));
            let mut any = false;
            for (i, px) in t.0.iter_mut().enumerate() {
                let m = match s {
                    Some(s) => crate::selection::limit(a.0[i] as u32, s.0[i]),
                    None => a.0[i] as u32,
                };
                if m == 0 {
                    continue;
                }
                any = true;
                *px = blend_paint(*px, rgb, m, preserve);
            }
            if any {
                layer.pixels.tiles.insert(*key, t);
                keys.push(*key);
            }
        }
        keys
    }

    /// Вернуть плитки, сохранённые `fill_preview`, без записи в историю.
    pub fn restore_tiles(&mut self, path: &[usize], tiles: &HashMap<Key, Option<Tile<Px>>>) -> Vec<Key> {
        let Some(layer) = self.layer_mut(path) else { return Vec::new() };
        let mut keys = Vec::new();
        for (key, t) in tiles {
            match t {
                Some(t) => {
                    layer.pixels.tiles.insert(*key, t.clone());
                }
                None => {
                    layer.pixels.tiles.remove(key);
                }
            }
            keys.push(*key);
        }
        keys.sort_unstable();
        keys
    }

    /// Откуда палочка и заливка берут цвет: сведённые слои с «Источником выбора», а если таких
    /// нет — пиксели слоя `path`.
    pub fn pick_source(&self, path: &[usize]) -> ColorMap {
        fn only_sources(layers: &[Layer]) -> (Vec<Layer>, bool) {
            let mut any = false;
            let out = layers
                .iter()
                .map(|l| {
                    let mut c = l.clone();
                    match &l.children {
                        Some(ch) => {
                            let (inner, a) = only_sources(ch);
                            any |= a || l.selection_source;
                            if !l.selection_source {
                                c.children = Some(inner);
                            }
                        }
                        None => {
                            any |= l.selection_source;
                            if !l.selection_source {
                                c.visible = false;
                            }
                        }
                    }
                    c
                })
                .collect();
            (out, any)
        }
        let (layers, any) = only_sources(&self.layers);
        if !any {
            return self.layer(path).map(|l| l.pixels.clone()).unwrap_or_default();
        }
        let mut out = ColorMap::new();
        let (tw, th) = ((self.width as i32 + TILE - 1) / TILE, (self.height as i32 + TILE - 1) / TILE);
        for ty in 0..th {
            for tx in 0..tw {
                let mut buf = vec![[0f32; 4]; TILE_LEN];
                render_group(&layers, (tx, ty), &mut buf, &self.rcx());
                if buf.iter().any(|p| p[3] > 0.0) {
                    out.tiles.insert((tx, ty), Tile(buf.iter().map(|p| from_f32(*p)).collect()));
                }
            }
        }
        out
    }

    /// Сведение видимых слоёв (или только опорных листьев) в прямоугольник `rect` — для
    /// опорных пикселей «Обхвата и заливки». Без фона холста, без полного холста.
    pub(crate) fn render_fill_reference_rect(
        &self,
        x0: i32,
        y0: i32,
        w: usize,
        h: usize,
        source_only: Option<std::sync::Arc<std::collections::HashSet<u64>>>,
    ) -> Vec<[u8; 4]> {
        let mut out = vec![[0u8; 4]; w * h];
        if w == 0 || h == 0 {
            return out;
        }
        let cx = Rcx { source_only, ..self.rcx() };
        let (x1, y1) = (x0 + w as i32, y0 + h as i32);
        let (k0, k1) = (crate::tile::key_of(x0, y0), crate::tile::key_of(x1 - 1, y1 - 1));
        // Рендерим плитками параллельно (по полосам плиточных строк), затем собираем результат.
        let bands: Vec<Vec<(i32, i32, usize, usize, Vec<[u8; 4]>)>> =
            crate::par::collect((k1.1 - k0.1 + 1) as usize, |bi| {
                let ky = k0.1 + bi as i32;
                let mut buf = vec![[0.0f32; 4]; TILE_LEN];
                let mut parts = Vec::new();
                for kx in k0.0..=k1.0 {
                    buf.fill([0.0f32; 4]);
                    render_group(&self.layers, (kx, ky), &mut buf, &cx);
                    let (tx, ty) = (kx * TILE, ky * TILE);
                    let (xs, xe) = (x0.max(tx), x1.min(tx + TILE));
                    let (ys, ye) = (y0.max(ty), y1.min(ty + TILE));
                    if xs >= xe || ys >= ye {
                        continue;
                    }
                    let sx0 = (xs - tx) as usize;
                    let sw = (xe - xs) as usize;
                    let sh = (ye - ys) as usize;
                    let mut crop = vec![[0u8; 4]; sw * sh];
                    for y in ys..ye {
                        let src_row = ((y - ty) * TILE) as usize;
                        let dst_row = (y - ys) as usize * sw;
                        for i in 0..sw {
                            crop[dst_row + i] = to_rgba8(from_f32(buf[src_row + sx0 + i]));
                        }
                    }
                    parts.push(((xs - x0), (ys - y0), sw, sh, crop));
                }
                parts
            });
        for band in bands {
            for (xs, ys, sw, sh, crop) in band {
                for row in 0..sh {
                    let dst = (ys as usize + row) * w + xs as usize;
                    out[dst..dst + sw].copy_from_slice(&crop[row * sw..(row + 1) * sw]);
                }
            }
        }
        out
    }

    /// Сведение сведённых слоёв всех видимых слоёв (без фона холста) — плитками.
    pub fn merged_pixels(&self) -> ColorMap {
        let mut out = ColorMap::new();
        let (tw, th) = ((self.width as i32 + TILE - 1) / TILE, (self.height as i32 + TILE - 1) / TILE);
        for ty in 0..th {
            for tx in 0..tw {
                let mut buf = vec![[0f32; 4]; TILE_LEN];
                render_group(&self.layers, (tx, ty), &mut buf, &self.rcx());
                if buf.iter().any(|p| p[3] > 0.0) {
                    out.tiles.insert((tx, ty), Tile(buf.iter().map(|p| from_f32(*p)).collect()));
                }
            }
        }
        out
    }

    /// «Яркость в прозрачность»: белое становится прозрачным, тёмное остаётся, цвет линий
    /// сохраняется (как «цвет в альфу» по белому). С выделением — только выделенное.
    pub fn luminance_to_alpha(&mut self, path: &[usize]) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        if layer.children.is_some() || !layer.paintable() {
            return Vec::new();
        }
        let mut tiles: TileBackup = Vec::new();
        for (key, t) in &layer.pixels.tiles {
            let sel = self.selection.tile(*key);
            let mut nt = t.clone();
            for (i, px) in nt.0.iter_mut().enumerate() {
                let s = sel.as_ref().map_or(ONE, |s| s.0[i] as u32);
                if s == 0 || px[3] == 0 {
                    continue;
                }
                let f = to_f32(*px);
                let a = f[3];
                let c = [f[0] / a, f[1] / a, f[2] / a];
                // новая альфа — насколько цвет темнее белого; цвет — такой, чтобы поверх белого было то же
                let na = (1.0 - c[0]).max(1.0 - c[1]).max(1.0 - c[2]);
                let out = if na <= 1e-6 {
                    [0.0; 4]
                } else {
                    let nc = c.map(|v| ((v - (1.0 - na)) / na).clamp(0.0, 1.0));
                    let aa = a * na;
                    [nc[0] * aa, nc[1] * aa, nc[2] * aa, aa]
                };
                let k = s as f32 / ONE as f32;
                let mixed = [0, 1, 2, 3].map(|c| f[c] + (out[c] - f[c]) * k);
                *px = from_f32(mixed);
            }
            tiles.push((*key, Some(nt)));
        }
        let keys = tiles.iter().map(|(k, _)| *k).collect();
        if !tiles.is_empty() {
            self.perform(vec![Op::Tiles { path: path.to_vec(), tiles }]);
        }
        keys
    }

    /// Новые кривые слоя и их пиксели — одна запись истории.
    pub fn set_vector_layer(&mut self, path: &[usize], vector: crate::layer::VectorData, pixels: ColorMap) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        let mut keys: Vec<Key> = layer.pixels.tiles.keys().copied().collect();
        keys.extend(pixels.tiles.keys().copied());
        keys.sort_unstable();
        keys.dedup();
        let tiles: TileBackup = keys.iter().map(|k| (*k, pixels.tiles.get(k).cloned())).collect();
        self.perform(vec![Op::Vector { path: path.to_vec(), vector: Some(vector) }, Op::Tiles { path: path.to_vec(), tiles }])
    }

    /// Новая сцена слоя 3D и её пиксели — одна запись истории.
    /// Сделать слой марионеткой (исходник — его рисунок) или снять её (рисунок — снова исходник).
    pub fn set_puppet(&mut self, path: &[usize], on: bool) -> Vec<Key> {
        let Some(l) = self.layer(path) else { return Vec::new() };
        if on {
            if l.puppet.is_some() || l.children.is_some() {
                return Vec::new();
            }
            let p = crate::puppet::Puppet::new(l.pixels.clone());
            return self.perform(vec![Op::Puppet { path: path.to_vec(), puppet: Some(Box::new(p)) }]);
        }
        let Some(p) = l.puppet.as_deref() else { return Vec::new() };
        let mut keys: Vec<Key> = l.pixels.tiles.keys().chain(p.source.tiles.keys()).copied().collect();
        keys.sort_unstable();
        keys.dedup();
        let tiles: TileBackup = keys.iter().map(|k| (*k, p.source.tiles.get(k).cloned())).collect();
        self.perform(vec![Op::Puppet { path: path.to_vec(), puppet: None }, Op::Tiles { path: path.to_vec(), tiles }])
    }

    /// Записать в историю правку марионетки, сделанную напрямую (`before` — как было).
    pub fn puppet_edited(&mut self, path: &[usize], before: crate::puppet::Puppet) {
        if self.layer(path).and_then(|l| l.puppet.as_deref()) == Some(&before) {
            return;
        }
        self.push_raw(vec![Op::Puppet { path: path.to_vec(), puppet: Some(Box::new(before)) }]);
    }

    /// Пересчитать пиксели слоёв-марионеток для текущего кадра (без записи в историю).
    pub fn update_puppets(&mut self) -> Vec<Key> {
        fn walk(layers: &mut [Layer], f: u32, keys: &mut Vec<Key>) {
            for l in layers {
                if let Some(c) = l.children.as_mut() {
                    walk(c, f, keys);
                } else if let Some(p) = l.puppet.as_deref() {
                    let px = p.frame(f);
                    keys.extend(l.pixels.tiles.keys().chain(px.tiles.keys()).copied());
                    l.pixels = px;
                }
            }
        }
        let mut keys = Vec::new();
        let f = self.timeline.frame;
        walk(&mut self.layers, f, &mut keys);
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// Метки папки анимации (с записью в историю); `None` — папка перестаёт быть анимацией.
    pub fn set_anim(&mut self, path: &[usize], anim: Option<crate::anim::AnimTrack>) -> Vec<Key> {
        self.perform(vec![Op::Anim { path: path.to_vec(), anim: anim.map(Box::new) }])
    }

    /// Переименовать слой; у cel папки анимации имя меняется и в метках (имя — уникальное в
    /// папке: при совпадении добавляется номер). Возвращает итоговое имя.
    pub fn rename_layer(&mut self, path: &[usize], name: &str) -> Option<String> {
        let (last, parent) = path.split_last()?;
        let old = self.layer(path)?.name.clone();
        let mut name = name.to_string();
        if let Some(p) = self.layer(parent).filter(|p| p.anim.is_some()) {
            let siblings: Vec<&str> = p.children.as_deref().unwrap_or(&[]).iter().enumerate().filter(|(i, _)| i != last).map(|(_, c)| c.name.as_str()).collect();
            let base = name.clone();
            let mut k = 2;
            while siblings.contains(&name.as_str()) {
                name = format!("{base}-{k}");
                k += 1;
            }
        }
        self.layer_mut(path)?.name = name.clone();
        if let Some(a) = self.layer_mut(parent).and_then(|p| p.anim.as_mut()) {
            a.rename(&old, &name);
        }
        Some(name)
    }

    pub fn set_scene_layer(&mut self, path: &[usize], scene: crate::layer::Scene3dData, pixels: ColorMap) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        let mut keys: Vec<Key> = layer.pixels.tiles.keys().copied().collect();
        keys.extend(pixels.tiles.keys().copied());
        keys.sort_unstable();
        keys.dedup();
        let tiles: TileBackup = keys.iter().map(|k| (*k, pixels.tiles.get(k).cloned())).collect();
        self.perform(vec![Op::Scene { path: path.to_vec(), scene: Some(Box::new(scene)) }, Op::Tiles { path: path.to_vec(), tiles }])
    }

    /// Сцена и пиксели слоя 3D без записи в историю (живая правка: камера, поза). Итог — потом
    /// `set_scene_layer` от прежнего состояния.
    pub fn set_scene_quiet(&mut self, path: &[usize], scene: Option<crate::layer::Scene3dData>, pixels: ColorMap) -> Vec<Key> {
        let Some(layer) = self.layer_mut(path) else { return Vec::new() };
        let mut keys: Vec<Key> = layer.pixels.tiles.keys().copied().collect();
        keys.extend(pixels.tiles.keys().copied());
        keys.sort_unstable();
        keys.dedup();
        layer.scene3d = scene.map(Box::new);
        layer.pixels = pixels;
        keys
    }

    /// Вставить слой без записи в историю — для живой правки (итог потом записывается обычным
    /// шагом, а этот снимается `remove_layer_quiet`).
    pub fn insert_layer_quiet(&mut self, path: &[usize], layer: Layer) -> Vec<Key> {
        self.apply_op(Op::Insert { path: path.to_vec(), layer: Box::new(layer) }).map_or(Vec::new(), |(_, k)| k)
    }

    /// Убрать слой без записи в историю.
    pub fn remove_layer_quiet(&mut self, path: &[usize]) -> (Option<Layer>, Vec<Key>) {
        match self.apply_op(Op::Remove { path: path.to_vec() }) {
            Some((Op::Insert { layer, .. }, k)) => (Some(*layer), k),
            _ => (None, Vec::new()),
        }
    }

    /// Заменить кривые и пиксели слоя без записи в историю (живая правка надписи).
    pub fn set_vector_quiet(&mut self, path: &[usize], vector: Option<crate::layer::VectorData>, pixels: ColorMap) -> Vec<Key> {
        let Some(layer) = self.layer_mut(path) else { return Vec::new() };
        let mut keys: Vec<Key> = layer.pixels.tiles.keys().copied().collect();
        keys.extend(pixels.tiles.keys().copied());
        keys.sort_unstable();
        keys.dedup();
        layer.vector = vector;
        layer.pixels = pixels;
        keys
    }

    /// Растеризовать слой контура или фигур: кривые отбрасываются, пиксели остаются; отмена —
    /// одним шагом.
    pub fn rasterize_layer(&mut self, path: &[usize]) -> Vec<Key> {
        if self.layer(path).is_none_or(|l| l.vector.is_none() && l.scene3d.is_none()) {
            return Vec::new();
        }
        let mut layers = self.layers.clone();
        fn at<'a>(ls: &'a mut [Layer], path: &[usize]) -> Option<&'a mut Layer> {
            let (first, rest) = path.split_first()?;
            let l = ls.get_mut(*first)?;
            if rest.is_empty() {
                Some(l)
            } else {
                at(l.children.as_deref_mut()?, rest)
            }
        }
        if let Some(l) = at(&mut layers, path) {
            l.vector = None;
            l.scene3d = None;
        }
        let selection = self.selection.mask.clone();
        self.perform(vec![Op::Canvas { width: self.width, height: self.height, layers, selection }])
    }

    /// «Применить стиль»: обводка, тень, свечение и наложение цвета становятся пикселями слоя
    /// (для SAI и PSD, которые стилей не знают); стиль снимается. Одна запись истории.
    pub fn bake_styles(&mut self, path: &[usize]) -> Vec<Key> {
        let Some(l) = self.layer(path) else { return Vec::new() };
        let Some(st) = l.styles.as_deref() else { return Vec::new() };
        if l.children.is_some() || l.adjust.is_some() {
            return Vec::new();
        }
        let n = (st.reach() + TILE - 1) / TILE;
        let mut keys: Vec<Key> = l.pixels.tiles.keys().flat_map(|k| (-n..=n).flat_map(move |dy| (-n..=n).map(move |dx| (k.0 + dx, k.1 + dy)))).collect();
        keys.sort_unstable();
        keys.dedup();
        let mut solo = l.clone();
        solo.opacity = 1.0;
        solo.mode = crate::blend::BlendMode::Normal;
        solo.visible = true;
        solo.clipping = false;
        solo.mask = None;
        let solo = [solo];
        let mut tiles: TileBackup = Vec::with_capacity(keys.len());
        for key in &keys {
            let mut buf = vec![[0f32; 4]; TILE_LEN];
            render_group(&solo, *key, &mut buf, &self.rcx());
            let tile: Vec<Px> = buf.iter().map(|c| from_f32(*c)).collect();
            tiles.push((*key, (!tile.iter().all(|p| p[3] == 0)).then(|| Tile(tile.into_boxed_slice()))));
        }
        let mut layer = self.layer(path).cloned().unwrap_or_else(|| Layer::new(""));
        layer.styles = None;
        for (k, t) in tiles {
            match t {
                Some(t) => {
                    layer.pixels.tiles.insert(k, t);
                }
                None => {
                    layer.pixels.tiles.remove(&k);
                }
            }
        }
        // слой целиком: стиль и пиксели возвращаются одной отменой
        let mut at = path.to_vec();
        let ops = vec![Op::Remove { path: at.clone() }, Op::Insert { path: std::mem::take(&mut at), layer: Box::new(layer) }];
        let mut k = self.perform(ops);
        k.extend(keys);
        k
    }

    /// «Свести всё»: все слои в один обычный слой (фон холста не входит).
    pub fn flatten_layers(&mut self) -> Vec<Key> {
        let mut layer = Layer::new("Слой 1");
        let (tw, th) = ((self.width as i32 + TILE - 1) / TILE, (self.height as i32 + TILE - 1) / TILE);
        for ty in 0..th {
            for tx in 0..tw {
                let mut buf = vec![[0f32; 4]; TILE_LEN];
                render_group(&self.layers, (tx, ty), &mut buf, &self.rcx());
                if buf.iter().any(|p| p[3] > 0.0) {
                    layer.pixels.tiles.insert((tx, ty), Tile(buf.iter().map(|p| from_f32(*p)).collect()));
                }
            }
        }
        let selection = self.selection.mask.clone();
        self.perform(vec![Op::Canvas { width: self.width, height: self.height, layers: vec![layer], selection }])
    }

    /// Сдвинуть только рамку выделения (Nudge в SAI при выделении) — одна запись истории.
    pub fn nudge_selection(&mut self, dx: i32, dy: i32) {
        if self.selection.is_empty() || (dx, dy) == (0, 0) {
            return;
        }
        let mask = crate::selection::shift_mask(&self.selection.mask, dx, dy);
        self.perform(vec![Op::Selection { mask }]);
    }

    /// Есть ли на слое `path` непрозрачные точки внутри выделения (без выделения — на всём слое).
    pub fn has_pixels_in_selection(&self, path: &[usize]) -> bool {
        let Some(layer) = self.layer(path) else { return false };
        let all = self.selection.mask.tiles.is_empty();
        layer.pixels.tiles.iter().any(|(key, t)| {
            if all {
                return t.0.iter().any(|p| p[3] > 0);
            }
            let Some(s) = self.selection.mask.tiles.get(key) else { return false };
            t.0.iter().zip(s.0.iter()).any(|(p, &m)| p[3] > 0 && m > 0)
        })
    }

    /// Расширить или сузить выделение на 1 px.
    pub fn grow_selection(&mut self, grow: bool) {
        let mut next = self.selection.clone();
        next.grow(grow);
        if next != self.selection {
            self.perform(vec![Op::Selection { mask: next.mask }]);
        }
    }

    /// Расширить или сузить выделение на `n` px (как в SAI: углы срезаются под 45°).
    pub fn grow_selection_by(&mut self, n: u32, grow: bool) {
        let mut next = self.selection.clone();
        next.grow_by(n, grow);
        if next != self.selection {
            self.perform(vec![Op::Selection { mask: next.mask }]);
        }
    }

    pub fn invert_selection(&mut self) {
        let mut next = self.selection.clone();
        next.invert(self.width, self.height);
        self.perform(vec![Op::Selection { mask: next.mask }]);
    }

    /// Переставляет слой на `delta` мест в той же стопке (+1 — выше). Возвращает новый путь.
    pub fn move_layer(&mut self, path: &[usize], delta: isize) -> Option<(Vec<usize>, Vec<Key>)> {
        let (last, parent) = path.split_last()?;
        let len = if parent.is_empty() { self.layers.len() } else { self.layer(parent)?.children.as_ref()?.len() };
        let to = *last as isize + delta;
        if to < 0 || to >= len as isize || delta == 0 {
            return None;
        }
        let layer = self.layer(path)?.clone();
        let mut dst = parent.to_vec();
        dst.push(to as usize);
        let keys = self.perform(vec![Op::Remove { path: path.to_vec() }, Op::Insert { path: dst.clone(), layer: Box::new(layer) }]);
        Some((dst, keys))
    }

    /// Переносит слой в стопку `parent` на место `index` (номер считается до переноса, как
    /// видно в списке; +1 — выше), в том числе в другую папку (с отменой). Возвращает новый путь.
    pub fn move_layer_to(&mut self, from: &[usize], parent: &[usize], index: usize) -> Option<(Vec<usize>, Vec<Key>)> {
        let (last, from_parent) = from.split_last()?;
        if parent.starts_with(from) {
            return None; // папку в саму себя
        }
        let len = if parent.is_empty() { self.layers.len() } else { self.layer(parent)?.children.as_ref()?.len() };
        if index > len {
            return None;
        }
        // после изъятия слоя номера за ним в той же стопке сдвигаются на один
        let mut dst = parent.to_vec();
        let n = from_parent.len();
        if dst.len() > n && dst.starts_with(from_parent) && dst[n] > *last {
            dst[n] -= 1;
        }
        let at = if parent == from_parent && index > *last { index - 1 } else { index };
        dst.push(at);
        if dst == from {
            return None;
        }
        let mut layer = self.layer(from)?.clone();
        // в папке анимации имена cel уникальны: метки ссылаются на cel по имени
        if parent != from_parent {
            if let Some(p) = self.layer(parent).filter(|p| p.anim.is_some()) {
                let names: Vec<&str> = p.children.as_deref().unwrap_or(&[]).iter().map(|c| c.name.as_str()).collect();
                let base = layer.name.clone();
                let mut k = 2;
                while names.contains(&layer.name.as_str()) {
                    layer.name = format!("{base}-{k}");
                    k += 1;
                }
            }
        }
        let mut ops = if parent == from_parent { Vec::new() } else { self.cel_leaves(from) };
        ops.extend([Op::Remove { path: from.to_vec() }, Op::Insert { path: dst.clone(), layer: Box::new(layer) }]);
        let keys = self.perform(ops);
        Some((dst, keys))
    }

    /// Задать или убрать маску слоя (с отменой).
    pub fn set_mask(&mut self, path: &[usize], mask: Option<crate::layer::LayerMask>) -> Vec<Key> {
        if self.layer(path).is_none() {
            return Vec::new();
        }
        self.perform(vec![Op::Mask { path: path.to_vec(), mask }])
    }

    /// Новая маска слоя: пустая, слой виден целиком (как в SAI).
    pub fn new_mask(&mut self, path: &[usize]) -> Vec<Key> {
        if self.layer(path).is_none_or(|l| l.mask.is_some()) {
            return Vec::new();
        }
        self.set_mask(path, Some(crate::layer::LayerMask { hide: MaskMap::new(), flags: [1, 1, 1, 0] }))
    }

    /// Применить маску: скрытое по маске стирается из пикселей слоя, маска убирается (с отменой).
    /// Только у обычных слоёв.
    pub fn apply_mask(&mut self, path: &[usize]) -> Vec<Key> {
        let Some(layer) = self.layer(path) else { return Vec::new() };
        let Some(mask) = &layer.mask else { return Vec::new() };
        if layer.children.is_some() {
            return Vec::new();
        }
        let mut pixels = layer.pixels.clone();
        for (key, tile) in pixels.tiles.iter_mut() {
            if let Some(m) = mask.hide.tiles.get(key) {
                for (px, &h) in tile.0.iter_mut().zip(m.0.iter()) {
                    let k = 0x4000 - h.min(0x4000) as u32;
                    *px = px.map(|c| ((c as u32 * k + 0x2000) >> 14) as u16);
                }
            }
        }
        let tiles: TileBackup = pixels.tiles.into_iter().map(|(k, t)| (k, Some(t))).collect();
        self.perform(vec![Op::Tiles { path: path.to_vec(), tiles }, Op::Mask { path: path.to_vec(), mask: None }])
    }

    /// Мазок в маске без записи в историю (показ, пока перо не поднято): `orig` — маска до мазка,
    /// `cover` — покрытие мазка (0..=ONE), `target` — значение маски, к которому ведёт мазок
    /// (0 — показать, 16384 — скрыть). Возвращает изменившиеся плитки.
    pub fn mask_stroke_preview(&mut self, path: &[usize], orig: &MaskMap, cover: &MaskMap, target: u16) -> Vec<Key> {
        let Some(mask) = self.layer_mut(path).and_then(|l| l.mask.as_mut()) else { return Vec::new() };
        let target = target.min(0x4000) as i32;
        let mut keys = Vec::new();
        for (key, c) in &cover.tiles {
            let base = orig.tiles.get(key);
            let tile = mask.hide.tile_mut(*key);
            for (i, &cv) in c.0.iter().enumerate() {
                let o = base.map_or(0, |t| t.0[i]) as i32;
                tile.0[i] = (o + ((target - o) * cv as i32 + (ONE as i32) / 2) / ONE as i32).clamp(0, 0x4000) as u16;
            }
            keys.push(*key);
        }
        keys
    }

    /// Записать мазок в маске в историю: `orig` — маска до мазка.
    pub fn mask_stroke_commit(&mut self, path: &[usize], orig: crate::layer::LayerMask) {
        if self.layer(path).is_some() {
            self.push(vec![Op::Mask { path: path.to_vec(), mask: Some(orig) }]);
        }
    }

    /// Сливает обычный слой с нижним обычным слоем той же стопки (с отменой): нижний получает
    /// результат наложения верхнего с его режимом и непрозрачностью, верхний убирается.
    /// Возвращает путь нижнего слоя.
    pub fn merge_down(&mut self, path: &[usize]) -> Option<(Vec<usize>, Vec<Key>)> {
        self.combine_down(path, false)
    }

    /// «Перенести на нижний», как в образце: рисунок слоя накладывается на нижний слой, а сам
    /// слой остаётся пустым (с отменой). Возвращает путь нижнего слоя.
    pub fn transfer_down(&mut self, path: &[usize]) -> Option<(Vec<usize>, Vec<Key>)> {
        self.combine_down(path, true)
    }

    fn combine_down(&mut self, path: &[usize], keep_upper: bool) -> Option<(Vec<usize>, Vec<Key>)> {
        let (last, parent) = path.split_last()?;
        if *last == 0 {
            return None;
        }
        let mut below = parent.to_vec();
        below.push(last - 1);
        let upper = self.layer(path)?;
        let lower = self.layer(&below)?;
        // слой 3D рисует сам себя: в него не сливают, и «перенести» его нельзя (сцена осталась бы)
        if upper.children.is_some() || lower.children.is_some() || lower.scene3d.is_some() || lower.adjust.is_some() || (keep_upper && (upper.scene3d.is_some() || upper.adjust.is_some())) {
            return None;
        }
        // У нижнего слоя с маской маска сначала применяется (как «Применить маску»), иначе она
        // легла бы и на рисунок верхнего; у верхнего маска учитывается при наложении. Итоговый
        // нижний слой — без маски.
        let lower_masked = lower.mask.is_some();
        // Нижний слой — как обычный непрозрачный «фон» пары; верхний — со своими свойствами.
        let mut base = lower.clone();
        base.mode = crate::blend::BlendMode::Normal;
        base.opacity = 1.0;
        base.visible = true;
        base.clipping = false;
        // стиль нижнего остаётся на слое (теперь и на рисунке верхнего), в пиксели не входит
        base.styles = None;
        let mut top = upper.clone();
        top.visible = true;
        let pair = [base, top];
        let mut keys: Vec<Key> = lower.pixels.tiles.keys().chain(upper.pixels.tiles.keys()).copied().collect();
        if let Some(m) = &lower.mask {
            keys.extend(m.hide.tiles.keys().copied());
        }
        // стиль верхнего выходит за его рисунок
        let n = upper.styles.as_deref().map_or(0, |s| (s.reach() + TILE - 1) / TILE);
        if n > 0 {
            let near: Vec<Key> = upper.pixels.tiles.keys().flat_map(|k| (-n..=n).flat_map(move |dy| (-n..=n).map(move |dx| (k.0 + dx, k.1 + dy)))).collect();
            keys.extend(near);
        }
        keys.sort_unstable();
        keys.dedup();
        let mut tiles: TileBackup = Vec::with_capacity(keys.len());
        for key in &keys {
            let mut buf = vec![[0f32; 4]; TILE_LEN];
            render_group(&pair, *key, &mut buf, &self.rcx());
            let tile: Vec<Px> = buf.iter().map(|c| from_f32(*c)).collect();
            if tile.iter().all(|p| p[3] == 0) {
                tiles.push((*key, None));
            } else {
                tiles.push((*key, Some(Tile(tile.into_boxed_slice()))));
            }
        }
        let second = if keep_upper {
            let upper_tiles: TileBackup = self.layer(path)?.pixels.tiles.keys().map(|k| (*k, None)).collect();
            Op::Tiles { path: path.to_vec(), tiles: upper_tiles }
        } else {
            Op::Remove { path: path.to_vec() }
        };
        // слитый в нижний слой уходит, и в папке анимации его кадры — пустые, как при удалении
        let mut ops = if keep_upper { Vec::new() } else { self.cel_leaves(path) };
        ops.push(Op::Tiles { path: below.clone(), tiles });
        if lower_masked {
            ops.push(Op::Mask { path: below.clone(), mask: None });
        }
        ops.push(second);
        let k = self.perform(ops);
        Some((below, k))
    }

    /// Что делал шаг истории — для окна истории. В шаге отмены лежит обратная операция (возврат
    /// слоя — значит, его удалили), в шаге повтора — прямая (`forward`).
    fn step_info(&self, e: &HistoryEntry, forward: bool) -> StepInfo {
        let name = |path: &[usize]| self.layer(path).map(|l| l.name.clone());
        let mut kind = StepKind::Other;
        let mut layer = None;
        for op in &e.0 {
            let (k, path): (StepKind, Option<&[usize]>) = match op {
                Op::Tiles { path, .. } | Op::TilesPacked { path, .. } | Op::TilesOnDisk { path, .. } => (StepKind::Paint, Some(path)),
                Op::Insert { layer: l, .. } => {
                    layer = layer.or(Some(l.name.clone()));
                    (if forward { StepKind::NewLayer } else { StepKind::DeleteLayer }, None)
                }
                Op::Remove { path } => (if forward { StepKind::DeleteLayer } else { StepKind::NewLayer }, Some(path)),
                Op::Selection { .. } => (StepKind::Selection, None),
                Op::Vector { path, .. } => (StepKind::Vector, Some(path)),
                Op::Puppet { path, .. } => (StepKind::Other, Some(path)),
                Op::Anim { path, .. } => (StepKind::Other, Some(path)),
                Op::Scene { path, .. } => (StepKind::Scene3d, Some(path)),
                Op::Mask { path, .. } => (StepKind::Mask, Some(path)),
                Op::Canvas { .. } => (StepKind::Canvas, None),
            };
            // главное действие шага: холст и слои важнее рисования и выделения
            if kind == StepKind::Other || (k as u8) < (kind as u8) {
                kind = k;
            }
            if layer.is_none() {
                layer = path.and_then(name);
            }
        }
        StepInfo { kind, layer }
    }

    /// Шаги отмены (самый старый первым) и повтора (ближайший первым).
    pub fn history_steps(&self) -> (Vec<StepInfo>, Vec<StepInfo>) {
        (self.undo.iter().map(|e| self.step_info(e, false)).collect(), self.redo.iter().rev().map(|e| self.step_info(e, true)).collect())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn size(&self) -> (i32, i32) {
        (self.width as i32, self.height as i32)
    }

    /// Задать фон холста кодом SAI (`bg_code`) и цветом; неизвестный код — белый непрозрачный.
    pub fn set_background(&mut self, code: u8, color: [u8; 3]) {
        let (opaque, kind) = (code & 0xf != 0, code >> 4);
        let ok = if opaque { kind <= 2 } else { kind <= 4 };
        self.bg_code = if ok { code } else { 0x01 };
        self.bg_color = color;
        self.background = match (self.bg_code & 0xf != 0, self.bg_code >> 4) {
            (false, _) => None,
            (true, 1) => Some([0, 0, 0]),
            (true, 2) => Some(color),
            _ => Some([255, 255, 255]),
        };
    }

    /// Чем показывается прозрачный холст в точке (x, y), как в SAI: шашка клетками 16 px или цвет.
    fn display_bg(&self, x: i32, y: i32) -> [f32; 4] {
        let g = |v: f32| [v, v, v, 1.0];
        let color = || [self.bg_color[0] as f32 / 255.0, self.bg_color[1] as f32 / 255.0, self.bg_color[2] as f32 / 255.0, 1.0];
        let kind = self.bg_code >> 4;
        // Младшие 4 бита — непрозрачность (см. `set_background` и описание `bg_code`):
        // непрозрачный лист всегда одноцветный, шашка бывает только у прозрачного.
        if self.bg_code & 0xf != 0 {
            return match kind {
                0 => g(1.0),
                1 => g(0.0),
                _ => color(),
            };
        }
        match kind {
            k @ (0 | 1) => {
                let odd = ((x >> 4) + (y >> 4)) & 1 == 1;
                // светлая: 0x4000 и 0x3800 из 0x4000; тёмная: 0x2000 и 0x1800
                let (a, b) = if k == 0 { (1.0, 0.875) } else { (0.5, 0.375) };
                g(if odd { b } else { a })
            }
            2 => g(1.0),
            3 => g(0.0),
            _ => color(),
        }
    }

    /// Цвет эффектов слоя (номер для `effects`/`paper`).
    /// Сведение для файла и команд: кадр таймлайна, без Onion skin.
    pub fn rcx(&self) -> Rcx {
        Rcx {
            size: self.size(),
            fx: self.fx(),
            paper: if self.background.is_some() { self.background_f32() } else { [1.0, 1.0, 1.0, 1.0] },
            frame: self.timeline.enabled.then_some(self.timeline.frame),
            onion: None,
            adjust: None,
            memo: None,
            sample_allowed: None,
            source_only: None,
        }
    }

    /// Сведение для экрана: ещё и Onion skin.
    pub fn rcx_display(&self) -> Rcx {
        let t = &self.timeline;
        Rcx { onion: (t.enabled && t.onion_on).then_some(t.onion), ..self.rcx() }
    }

    /// Сведённая картинка кадра `frame` (для вывода анимации): RGBA по 8 бит, с фоном холста.
    pub fn flatten_frame(&self, frame: u32) -> Vec<u8> {
        let cx = Rcx { frame: Some(frame), ..self.rcx() };
        let (w, h) = (self.width as i32, self.height as i32);
        let bg = self.background_f32();
        let isolate_adjust = self.has_adjust();
        let paper = self.paper_backdrop();
        let render_bg = paper.unwrap_or(if isolate_adjust { [0.0; 4] } else { bg });
        let canvas_fx = self.canvas_paper_fx();
        // размер — в usize: w·h·4 в i32 переполнялся уже на холсте 23170×23170
        let mut out = vec![0u8; w as usize * h as usize * 4];
        for ty in 0..(h + TILE - 1) / TILE {
            for tx in 0..(w + TILE - 1) / TILE {
                let mut buf = vec![render_bg; TILE_LEN];
                render_group(&self.layers, (tx, ty), &mut buf, &cx);
                if isolate_adjust {
                    composite_background(&mut buf, paper.unwrap_or(bg));
                }
                if let Some(fx) = &canvas_fx {
                    fx.apply_f32_tile(&mut buf, tx * TILE, ty * TILE);
                }
                for y in 0..TILE {
                    let py = ty * TILE + y;
                    if py >= h {
                        break;
                    }
                    for x in 0..TILE {
                        let px = tx * TILE + x;
                        if px >= w {
                            break;
                        }
                        let o = (py as usize * w as usize + px as usize) * 4;
                        out[o..o + 4].copy_from_slice(&to_rgba8(from_f32(buf[(y * TILE + x) as usize])));
                    }
                }
            }
        }
        out
    }

    pub fn fx(&self) -> u8 {
        crate::paper::fx_of(&self.effect_color)
    }

    fn background_f32(&self) -> [f32; 4] {
        match self.background {
            Some(c) => [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, 1.0],
            None => [0.0; 4],
        }
    }

    /// Есть ли в стопке видимый слой коррекции. Коррекция должна видеть только рисунок слоёв,
    /// а не фон холста или шашку прозрачности: иначе CMYK/сетка печатают сам фон.
    fn has_adjust(&self) -> bool {
        fn walk(layers: &[Layer]) -> bool {
            layers.iter().filter(|l| l.visible).any(|l| l.adjust.is_some() || l.children.as_deref().is_some_and(walk))
        }
        walk(&self.layers)
    }

    /// Есть ли в стопке видимый слой коррекции (для GPU-показа: изоляция от фона/шашки).
    pub fn has_adjust_layer(&self) -> bool {
        self.has_adjust()
    }

    /// Печатная коррекция (CMYK, «网点» или «线条强化») кладёт краску на бумагу, а не на шашку
    /// прозрачности. На прозрачном холсте бумага белая; на цветном — цвет холста.
    fn paper_backdrop(&self) -> Option<[f32; 4]> {
        fn walk(layers: &[Layer]) -> bool {
            layers.iter().filter(|l| l.visible).any(|l| {
                matches!(
                    l.adjust,
                    Some(crate::adjust::Adjust::CmykScreenPrint(_) | crate::adjust::Adjust::Halftone(_) | crate::adjust::Adjust::LineArt(_))
                ) || l.children.as_deref().is_some_and(walk)
            })
        }
        if !walk(&self.layers) {
            return None;
        }
        Some(if self.background.is_some() { self.background_f32() } else { [1.0, 1.0, 1.0, 1.0] })
    }

    /// Бумага, которую видно под слоями коррекции. В отличие от [`Self::paper_backdrop`]
    /// она не участвует в расчёте краски: «Цветовой баланс» не должен тонировать пустой лист.
    fn paper_display(&self) -> Option<[f32; 4]> {
        fn walk(layers: &[Layer]) -> bool {
            layers.iter().filter(|l| l.visible).any(|l| {
                matches!(
                    l.adjust,
                    Some(
                        crate::adjust::Adjust::CmykScreenPrint(_)
                            | crate::adjust::Adjust::Halftone(_)
                            | crate::adjust::Adjust::LineArt(_)
                            | crate::adjust::Adjust::ChromaticAberration(_)
                            | crate::adjust::Adjust::Details(_)
                            | crate::adjust::Adjust::ColorBalance(_)
                    )
                ) || l.children.as_deref().is_some_and(walk)
            })
        }
        if !walk(&self.layers) {
            return None;
        }
        Some(if self.background.is_some() { self.background_f32() } else { [1.0, 1.0, 1.0, 1.0] })
    }

    /// Цвет отображения пустой плитки, если он одинаков по всему холсту: сплошной лист,
    /// белый/чёрный/цветной фон. Шашка прозрачного холста по плитке не одноцветна.
    fn uniform_display_bg(&self) -> Option<[f32; 4]> {
        let kind = self.bg_code >> 4;
        let color = || [self.bg_color[0] as f32 / 255.0, self.bg_color[1] as f32 / 255.0, self.bg_color[2] as f32 / 255.0, 1.0];
        if self.bg_code & 0xf != 0 {
            return Some(match kind {
                0 => [1.0, 1.0, 1.0, 1.0],
                1 => [0.0, 0.0, 0.0, 1.0],
                _ => color(),
            });
        }
        match kind {
            0 | 1 => None,
            2 => Some([1.0, 1.0, 1.0, 1.0]),
            3 => Some([0.0, 0.0, 0.0, 1.0]),
            _ => Some(color()),
        }
    }

    /// Пространственная коррекция читает соседей или строит сетку от координат пикселя,
    /// поэтому на пустой плитке не сводится к одной точке. Остальные виды — точечные.
    fn adjust_is_spatial(a: &crate::adjust::Adjust) -> bool {
        matches!(
            a,
            crate::adjust::Adjust::CmykScreenPrint(_)
                | crate::adjust::Adjust::LineArt(_)
                | crate::adjust::Adjust::Halftone(_)
                | crate::adjust::Adjust::ChromaticAberration(_)
                | crate::adjust::Adjust::Details(_)
        )
    }

    /// Пустая плитка при коррекции: если бумага белая и коррекции печатные, на ней ничего
    /// не появляется — её можно класть белым, не сводя стопку. Точечные коррекции не трогают
    /// прозрачный пиксель, поэтому на пустой плитке виден ровно фон/бумага — тоже константа
    /// (кроме шашки прозрачного холста). Иначе `None` (сводить целиком).
    fn blank_color(&self) -> Option<[f32; 4]> {
        if !self.has_adjust() {
            return self.background.map(|_| self.background_f32());
        }
        fn pointwise_only(layers: &[Layer]) -> bool {
            layers.iter().filter(|l| l.visible && l.opacity > 0.0).all(|l| {
                if l.clipping || l.mask.is_some() {
                    return false;
                }
                match (&l.adjust, &l.children) {
                    (Some(a), None) => !Document::adjust_is_spatial(a),
                    (None, Some(children)) => pointwise_only(children),
                    (None, None) => true,
                    (Some(_), Some(_)) => false,
                }
            })
        }
        if pointwise_only(&self.layers) {
            // «Цветовой баланс» просит бумагу для показа (белую на прозрачном холсте),
            // остальные точечные коррекции не видны на пустом месте — показываем фон.
            if self.paper_display().is_some() {
                return Some(if self.background.is_some() { self.background_f32() } else { [1.0, 1.0, 1.0, 1.0] });
            }
            return self.uniform_display_bg();
        }
        // важны только слои коррекции: обычные слои пустую плитку не трогают (`blank` это уже
        // проверил), а печатные коррекции на белой бумаге ничего не меняют
        fn adjustments_only(layers: &[Layer]) -> bool {
            layers.iter().filter(|l| l.visible).all(|l| match &l.adjust {
                Some(crate::adjust::Adjust::CmykScreenPrint(_)
                | crate::adjust::Adjust::Halftone(_)
                | crate::adjust::Adjust::LineArt(_)
                | crate::adjust::Adjust::ChromaticAberration(_)
                | crate::adjust::Adjust::Details(_)
                | crate::adjust::Adjust::ColorBalance(_)) => l.mask.is_none(),
                Some(_) => false,
                None => l.children.as_deref().is_none_or(adjustments_only),
            })
        }
        let paper = self.paper_display()?;
        (paper == [1.0, 1.0, 1.0, 1.0] && adjustments_only(&self.layers)).then_some(paper)
    }

    /// Для сведения на видеокарте: фон и слои снизу вверх со своими номером режима
    /// (`BlendMode::ALL`) и непрозрачностью. `None` — есть то, что умеет только процессор: годятся
    /// лишь обычные слои, как в быстрой ветке `render_group`, и сквозные папки без ослабления.
    pub fn gpu_stack(&self) -> Option<([f32; 4], GpuStack<'_>, bool)> {
        self.gpu_stack_with(None)
    }

    /// То же, но с подменой параметров коррекций на снимок прохода показа (`uid` → коррекция):
    /// протяжка ползунка тогда считает все плитки одной пачки одинаковыми параметрами.
    /// Поддерживаются все виды коррекций с режимом наложения, непрозрачностью и маской слоя;
    /// цепочечный проход умеет несколько пространственных коррекций и большой запас выборки.
    pub fn gpu_stack_with(&self, adjust: Option<&HashMap<u64, crate::adjust::Adjust>>) -> Option<([f32; 4], GpuStack<'_>, bool)> {
        fn paper_active(l: &Layer) -> bool {
            l.paper.as_ref().is_some_and(|p| {
                p.enabled
                    && p.color_mode == crate::paper::PaperColorMode::Sai
                    && p.strength != 0
                    && p.texture.is_some()
            })
        }
        fn styles_outer_active(l: &Layer) -> bool {
            l.styles.as_deref().is_some_and(|s| s.stroke.is_some() || s.shadow.is_some() || s.glow.is_some())
        }
        fn plain_normal_ok(l: &Layer) -> bool {
            !l.clipping
                && l.children.is_none()
                && l.adjust.is_none()
                && l.mode == crate::blend::BlendMode::Normal
                && !paper_active(l)
                && !styles_outer_active(l)
        }
        fn collect_plain_normal<'a>(layers: &'a [Layer], out: &mut Vec<&'a Layer>) -> bool {
            let mut i = 0usize;
            while i < layers.len() {
                let l = &layers[i];
                if l.clipping {
                    return false;
                }
                let mut end = i + 1;
                while end < layers.len() && layers[end].clipping {
                    end += 1;
                }
                let has_clips = end > i + 1;
                i = end;
                if !l.visible || l.opacity <= 0.0 {
                    continue;
                }
                if let Some(ch) = &l.children {
                    let pass_ok = l.pass_through && l.opacity >= 1.0 && !has_clips;
                    let iso_ok = !l.pass_through
                        && l.mode == crate::blend::BlendMode::Normal
                        && l.opacity >= 1.0
                        && l.mask.is_none()
                        && l.anim.is_none()
                        && !paper_active(l)
                        && !has_clips;
                    if !(pass_ok || iso_ok) || !collect_plain_normal(ch, out) {
                        return false;
                    }
                } else {
                    if has_clips || !plain_normal_ok(l) {
                        return false;
                    }
                    out.push(l);
                }
            }
            true
        }
        fn add<'a>(layers: &'a [Layer], out: &mut Vec<GpuOp<'a>>, adjust: Option<&HashMap<u64, crate::adjust::Adjust>>) -> Option<()> {
            let mut i = 0usize;
            while i < layers.len() {
                let l = &layers[i];
                let mut end = i + 1;
                if !l.clipping {
                    while end < layers.len() && layers[end].clipping {
                        end += 1;
                    }
                }
                let attached = &layers[i + 1..end];
                i = end;
                if !l.visible || l.opacity <= 0.0 {
                    continue;
                }
                if let Some(ch) = &l.children {
                    // Полупроходная папка без прикреплённых слоёв и без ослабления: CPU берёт
                    // быструю ветку `render_group_over_base` и не применяет ни анимацию, ни
                    // эффекты/бумагу/стили самой папки, ни её режим/маску. Любое отличие —
                    // только CPU-ветка (консервативный отказ).
                    if l.pass_through && l.opacity >= 1.0 && attached.is_empty() {
                        add(ch, out, adjust)?;
                        continue;
                    }
                    // Изолированная папка «Обычный» 100 % без маски/бумаги/анимации/клипов:
                    // её содержимое можно сплющить, если внутри только обычные слои «Обычный»
                    // без эффектов/бумаги/внешних стилей/коррекций/вложенных не-обычных групп.
                    // Композиция Normal ассоциативна, результат совпадает с группой над фоном.
                    let iso_ok = !l.pass_through
                        && l.mode == crate::blend::BlendMode::Normal
                        && l.opacity >= 1.0
                        && l.mask.is_none()
                        && l.anim.is_none()
                        && !paper_active(l)
                        && attached.is_empty();
                    if iso_ok {
                        let mut flat = Vec::new();
                        if collect_plain_normal(ch, &mut flat) {
                            for fl in flat {
                                let mode = crate::blend::BlendMode::ALL.iter().position(|m| *m == fl.mode)? as u32;
                                out.push(GpuOp::Layer(fl, mode, fl.opacity.clamp(0.0, 1.0)));
                            }
                            continue;
                        }
                    }
                    // Изолированная папка с единственным обычным дочерним слоем: группа на
                    // прозрачной подложке даёт ровно содержимое этого слоя, поэтому маску
                    // дочернего слоя/эффект сохраняем, а режим и непрозрачность папки
                    // переносим на сам слой. Маска/бумага/анимация самой папки — только CPU.
                    if !l.pass_through
                        && l.mask.is_none()
                        && l.anim.is_none()
                        && !paper_active(l)
                        && attached.is_empty()
                        && ch.iter().filter(|c| c.visible && c.opacity > 0.0).count() == 1
                    {
                        let c = ch.iter().find(|c| c.visible && c.opacity > 0.0).unwrap();
                        if !c.clipping
                            && c.children.is_none()
                            && c.adjust.is_none()
                            && !paper_active(c)
                            && !styles_outer_active(c)
                        {
                            let mode = crate::blend::BlendMode::ALL.iter().position(|m| *m == l.mode)? as u32;
                            out.push(GpuOp::Layer(c, mode, (c.opacity * l.opacity).clamp(0.0, 1.0)));
                            continue;
                        }
                    }
                    return None;
                }
                if l.adjust.is_none() && (paper_active(l) || styles_outer_active(l)) {
                    return None;
                }
                let mode = crate::blend::BlendMode::ALL.iter().position(|m| *m == l.mode)? as u32;
                let opacity = l.opacity.clamp(0.0, 1.0);
                let effective_clips: Vec<&Layer> = attached
                    .iter()
                    .filter(|c| c.visible && c.opacity > 0.0)
                    .collect();
                if !effective_clips.is_empty() {
                    // Группа обтравки: база и прикреплённые слои должны быть обычными
                    // пиксельными слоями без эффектов/бумаги/стилей/коррекций.
                    if l.adjust.is_some() {
                        return None;
                    }
                    let mut clips = Vec::with_capacity(effective_clips.len());
                    for c in effective_clips {
                        if c.children.is_some() || c.adjust.is_some() || paper_active(c) {
                            return None;
                        }
                        let cmode = crate::blend::BlendMode::ALL.iter().position(|m| *m == c.mode)? as u32;
                        clips.push(GpuClip { layer: c, mode: cmode, opacity: c.opacity.clamp(0.0, 1.0) });
                    }
                    out.push(GpuOp::ClipGroup { base: l, mode, opacity, clips });
                    continue;
                }
                let a = adjust.and_then(|m| m.get(&l.uid)).or(l.adjust.as_ref());
                let mask = l.mask.as_ref().map(|m| &m.hide);
                let adj = GpuAdj { uid: l.uid, opacity, mode, mask };
                if let Some(a) = a {
                    use crate::adjust::Adjust;
                    let plain_bc = opacity == 1.0 && mode == 0 /* Normal */ && mask.is_none();
                    match a {
                        Adjust::BrightnessContrast(bc) if plain_bc && bc.depth == 0 => {
                            out.push(GpuOp::Brightness { brightness: bc.brightness, contrast: bc.contrast, adj });
                        }
                        Adjust::Curves(c) => {
                            let luts = crate::curves::curve_luts(c);
                            out.push(GpuOp::Curves { luts, adj });
                        }
                        Adjust::CmykScreenPrint(c) => out.push(GpuOp::Cmyk(*c, adj)),
                        Adjust::Halftone(h) => out.push(GpuOp::Halftone(*h, adj)),
                        Adjust::LineArt(la) => out.push(GpuOp::LineArt(*la, adj)),
                        Adjust::Details(d) => out.push(GpuOp::Details(*d, adj)),
                        Adjust::ChromaticAberration(ca) => out.push(GpuOp::Chroma { ca: *ca, adj }),
                        Adjust::GradientMap(_)
                        | Adjust::Levels(_)
                        | Adjust::HueSaturation(_)
                        | Adjust::Invert
                        | Adjust::Posterize(_)
                        | Adjust::Threshold(_)
                        | Adjust::ColorBalance(_)
                        | Adjust::BrightnessContrast(_) => {
                            out.push(GpuOp::Point { adjust: a.clone(), adj });
                        }
                        Adjust::Unsupported(_) => {}
                    }
                    continue;
                }
                out.push(GpuOp::Layer(l, mode, opacity));
            }
            Some(())
        }
        let bg = if self.background.is_some() {
            self.background_f32()
        } else if let Some(p) = self.paper_display() {
            p
        } else {
            [0.0; 4]
        };
        let mut out = Vec::new();
        add(&self.layers, &mut out, adjust)?;
        let isolate = out.iter().any(|op| !matches!(op, GpuOp::Layer { .. } | GpuOp::ClipGroup { .. }));
        let canvas = (self.width as i32, self.height as i32);
        let mut margin = 0i32;
        let mut n_spatial = 0usize;
        let mut has_chroma = false;
        let mut has_clip_group = false;
        for op in &out {
            match op {
                GpuOp::ClipGroup { .. } => has_clip_group = true,
                GpuOp::Details(d, _) => {
                    n_spatial += 1;
                    margin += d.reach(canvas).max(0);
                }
                GpuOp::LineArt(..) => {
                    n_spatial += 1;
                    margin += GPU_LINEART_MARGIN;
                }
                GpuOp::Chroma { ca, .. } => {
                    n_spatial += 1;
                    has_chroma = true;
                    margin += ca.reach().max(0);
                }
                GpuOp::Layer(l, ..) => {
                    let r = crate::effects::fringe_reach(l);
                    if r > 0 {
                        n_spatial += 1;
                        margin += r;
                    }
                }
                GpuOp::ClipGroup { base, clips, .. } => {
                    let r = crate::effects::fringe_reach(base)
                        .max(clips.iter().map(|c| crate::effects::fringe_reach(c.layer)).max().unwrap_or(0));
                    if r > 0 {
                        n_spatial += 1;
                        margin += r;
                    }
                }
                _ => {}
            }
        }
        if n_spatial > 0 && margin > GPU_CHAIN_MAX_MARGIN {
            return None;
        }
        let has_layer_fx = out.iter().any(|op| match op {
            GpuOp::Layer(l, ..) => {
                matches!(l.effect.as_ref(), Some(crate::effects::Effect::Binary { .. }))
                    || crate::effects::fringe_reach(l) > 0
                    || l.styles.as_deref().and_then(|s| s.overlay).is_some_and(|o| o.opacity > 0)
            }
            GpuOp::ClipGroup { base, clips, .. } => {
                let f = |l: &Layer| {
                    matches!(l.effect.as_ref(), Some(crate::effects::Effect::Binary { .. }))
                        || crate::effects::fringe_reach(l) > 0
                        || l.styles.as_deref().and_then(|s| s.overlay).is_some_and(|o| o.opacity > 0)
                };
                f(base) || clips.iter().any(|c| f(c.layer))
            }
            _ => false,
        });
        if has_clip_group || has_layer_fx || has_chroma || n_spatial > 1 || margin > TILE as i32 {
            return Some((bg, out, isolate));
        }
        if let Some(pos) = out.iter().position(|op| matches!(op, GpuOp::LineArt(..) | GpuOp::Details(..))) {
            let mut n_layer = 0usize;
            for op in &out[..pos] {
                match op {
                    GpuOp::Layer(..) => n_layer += 1,
                    GpuOp::Cmyk(..) | GpuOp::Halftone(..) | GpuOp::Brightness { .. } | GpuOp::Curves { .. } | GpuOp::Point { .. } => {}
                    _ => return None,
                }
            }
            if n_layer == 0 {
                return None;
            }
        }
        Some((bg, out, isolate))
    }

    /// Флаги и цвета шашки для финального вывода GPU-live: бит 0 — шашка кладётся под
    /// полупрозрачный результат (после «小p»), бит 1 — шашка является базой до слоёв.
    pub fn gpu_live_post(&self, has_adjust: bool) -> (u32, [f32; 4], [f32; 4]) {
        let c0 = self.display_bg(0, 0);
        let c1 = self.display_bg(16, 0);
        if self.background.is_some() || self.paper_display().is_some() {
            return (0, c0, c1);
        }
        if self.display_transparent_with_paper() || has_adjust {
            (1, c0, c1)
        } else {
            (2, c0, c1)
        }
    }

    /// Включена ли холстовая текстура «小p» с найденной текстурой.
    /// Прозрачный холст с активной «小p»: базовые плитки хранят настоящую альфу, а шашка
    /// подмешивается только при выводе на экран (`canvas_paper_display_bytes`).
    pub fn canvas_paper_transparent_base(&self) -> bool {
        self.display_transparent_with_paper()
    }

    pub fn canvas_paper_active(&self) -> bool {
        self.canvas_paper.as_ref().is_some_and(|p| {
            p.enabled && p.color_mode == crate::paper::PaperColorMode::XiaoP && p.texture.is_some()
        })
    }

    /// Совместимость со старыми файлами: слой с бумагой «小p» переносится в холстовую
    /// текстуру (`canvas_paper`), чтобы применяться ко всем слоям сразу; SAI-бумага слоёв
    /// остаётся на местах без изменений.
    pub fn promote_legacy_canvas_paper(&mut self) {
        fn walk(layers: &mut [Layer], found: &mut Option<crate::paper::Paper>) {
            for l in layers {
                if let Some(p) = l.paper.take() {
                    if p.color_mode == crate::paper::PaperColorMode::XiaoP {
                        if found.is_none() {
                            *found = Some(p);
                        }
                    } else {
                        l.paper = Some(p);
                    }
                }
                if let Some(children) = l.children.as_mut() {
                    walk(children, found);
                }
            }
        }
        let have = self.canvas_paper.is_some();
        let mut found = self.canvas_paper.take();
        walk(&mut self.layers, &mut found);
        if have && found.is_some() {
            // Уже была холстовая текстура: убираем дублирующие послойные «小p», оставляя её.
            // (found получил первую слойную копию только если canvas_paper был None — здесь он Some.)
        }
        self.canvas_paper = found;
    }

    /// Готовый к наложению эффект холстовой текстуры (если он включён).
    pub fn canvas_paper_fx(&self) -> Option<crate::canvas_paper::CanvasPaperFx> {
        crate::canvas_paper::CanvasPaperFx::new(self.canvas_paper.as_ref(), self.width, self.height)
    }

    /// Довести базовую плитку (`DisplayRender::skip_canvas_paper`) до экранного вида:
    /// наложить холстовую текстуру «小p» и, на прозрачном холсте, шашку под ней.
    /// Для прозрачного холста с «小p» базовая плитка хранит настоящую альфу слоёв.
    pub fn canvas_paper_display_bytes(&self, key: Key, base: &[u8]) -> Vec<u8> {
        let mut out = base.to_vec();
        let fx = self.canvas_paper_fx();
        let transparent = self.display_transparent_with_paper();
        if let Some(fx) = &fx {
            fx.apply_rgba_tile(&mut out, key.0 * TILE, key.1 * TILE);
        }
        if transparent && out.len() >= TILE_LEN * 4 {
            let (x0, y0) = (key.0 * TILE, key.1 * TILE);
            // Шашка постоянна внутри клетки 16 px (x0 кратен 64), поэтому фон клетки
            // берём раз на строку и блок, а не считаем `display_bg` + float на каждую точку.
            let mut bg = [[0u8; 3]; 4];
            for row in 0..TILE {
                if row & 15 == 0 {
                    for (b, c) in bg.iter_mut().enumerate() {
                        let p = self.display_bg_rgba(x0 + b as i32 * 16, y0 + row);
                        *c = [p[0], p[1], p[2]];
                    }
                }
                for col in 0..TILE {
                    let i = (row as usize * TILE as usize + col as usize) * 4;
                    let au = out[i + 3];
                    if au == 255 {
                        continue;
                    }
                    let cell = bg[(col as usize) >> 4];
                    if au == 0 {
                        out[i] = cell[0];
                        out[i + 1] = cell[1];
                        out[i + 2] = cell[2];
                        out[i + 3] = 255;
                        continue;
                    }
                    let a = au as f32 / 255.0;
                    let inv = 1.0 - a;
                    for c in 0..3 {
                        out[i + c] = (out[i + c] as f32 * a + cell[c] as f32 * inv + 0.5).clamp(0.0, 255.0) as u8;
                    }
                    out[i + 3] = 255;
                }
            }
        }
        out
    }

    /// Предрасчёт для показа: флаги стопки одинаковы для всех плиток кадра. Считать их на
    /// каждую плитку (обход всех слоёв) дорого на больших холстах — берём один раз на пачку.
    pub fn display_render(&self) -> DisplayRender {
        DisplayRender {
            cx: Rcx { memo: Some(std::sync::Arc::new(HashMemo::default())), ..self.rcx_display() },
            isolate_adjust: self.has_adjust(),
            paper: self.paper_backdrop(),
            display_paper: self.paper_display(),
            line_art: has_line_art(&self.layers),
            gpu: line_art_field_gpu(),
            blank: self.blank_color(),
            skip_canvas_paper: false,
        }
    }

    /// То же, но параметры слоёв коррекции берутся из снимка `adjust` (UID слоя → коррекция).
    /// Нужно для многокадрового пересчёта при перетаскивании ползунка: пока проход не завершён,
    /// все его плитки считаются с одними и теми же параметрами, а не с разными по кадру.
    pub fn display_render_with(&self, adjust: Option<Arc<HashMap<u64, crate::adjust::Adjust>>>) -> DisplayRender {
        let mut r = self.display_render();
        if adjust.is_some() {
            r.cx.adjust = adjust;
        }
        r
    }

    /// Снимок параметров всех слоёв коррекции по UID (для `display_render_with`).
    pub fn adjust_snapshot(&self) -> HashMap<u64, crate::adjust::Adjust> {
        fn walk(ls: &[Layer], out: &mut HashMap<u64, crate::adjust::Adjust>) {
            for l in ls {
                if let Some(a) = &l.adjust {
                    out.insert(l.uid, a.clone());
                }
                if let Some(ch) = &l.children {
                    walk(ch, out);
                }
            }
        }
        let mut out = HashMap::new();
        walk(&self.layers, &mut out);
        out
    }

    /// Разрешённые uid слоёв для пробы «текущий и нижние без коррекций»: все обычные слои
    /// не выше `target` включительно; если `target` — папка, то и все её дети.
    fn sample_allowed_uids(&self, target: &[usize]) -> Option<HashSet<u64>> {
        fn add_subtree(l: &Layer, out: &mut HashSet<u64>) {
            out.insert(l.uid);
            if let Some(ch) = &l.children {
                for c in ch {
                    add_subtree(c, out);
                }
            }
        }
        fn walk(layers: &[Layer], target: &[usize], out: &mut HashSet<u64>) -> bool {
            let Some(&idx) = target.first() else { return false };
            for (i, l) in layers.iter().enumerate() {
                if i == idx {
                    out.insert(l.uid);
                    let rest = &target[1..];
                    if rest.is_empty() {
                        if let Some(ch) = &l.children {
                            for c in ch {
                                add_subtree(c, out);
                            }
                        }
                        return true;
                    }
                    return l.children.as_deref().is_some_and(|ch| walk(ch, rest, out));
                }
                add_subtree(l, out);
            }
            false
        }
        let mut out = HashSet::new();
        walk(&self.layers, target, &mut out).then_some(out)
    }

    /// Проба цвета пипеткой по правилу «текущий и нижние слои без коррекций»: сводятся только
    /// видимые обычные слои не выше `selected` включительно, без слоёв коррекции, фона,
    /// печатной бумаги и холстовой текстуры. Возвращает straight RGBA точки (`None` вне
    /// холста). Полупрозрачный край сохраняет свой цвет и альфу, поэтому добавление
    /// коррекции или холстовой текстуры на пробу не влияет.
    pub fn sample_current_and_below_unadjusted(&self, selected: &[usize], x: i32, y: i32) -> Option<[u8; 4]> {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return None;
        }
        let allowed = self.sample_allowed_uids(selected)?;
        let key = (x.div_euclid(TILE), y.div_euclid(TILE));
        let cx = Rcx {
            size: (self.width as i32, self.height as i32),
            fx: self.fx(),
            paper: [0.0; 4],
            frame: None,
            onion: None,
            adjust: None,
            memo: None,
            sample_allowed: Some(Arc::new(allowed)),
            source_only: None,
        };
        let mut buf = vec![[0.0f32; 4]; TILE_LEN];
        render_group_over(&self.layers, key, &mut buf, &cx, None);
        let i = (y.rem_euclid(TILE) * TILE + x.rem_euclid(TILE)) as usize;
        Some(to_rgba8(from_f32(buf[i])))
    }

    /// Проба участка пипеткой в режиме узора по тому же правилу «текущий и нижние слои без
    /// коррекций»: `w×h` точек, начиная с `(x0, y0)`; точки за краями холста повторяют крайний
    /// пиксель (как в PhotoCraft). Возвращает straight RGBA8 построчно.
    pub fn sample_patch_current_and_below_unadjusted(&self, selected: &[usize], x0: i32, y0: i32, w: u32, h: u32) -> Vec<[u8; 4]> {
        let (w, h) = (w as usize, h as usize);
        let mut out = vec![[0u8; 4]; w * h];
        let Some(allowed) = self.sample_allowed_uids(selected) else { return out };
        let (dw, dh) = (self.width as i32, self.height as i32);
        if dw <= 0 || dh <= 0 || w == 0 || h == 0 {
            return out;
        }
        let cx = Rcx {
            size: (dw, dh),
            fx: self.fx(),
            paper: [0.0; 4],
            frame: None,
            onion: None,
            adjust: None,
            memo: None,
            sample_allowed: Some(Arc::new(allowed)),
            source_only: None,
        };
        let mut tile_cache: HashMap<Key, Vec<[f32; 4]>> = HashMap::new();
        for yy in 0..h {
            let sy = (y0 + yy as i32).clamp(0, dh - 1);
            for xx in 0..w {
                let sx = (x0 + xx as i32).clamp(0, dw - 1);
                let key = (sx.div_euclid(TILE), sy.div_euclid(TILE));
                let buf = tile_cache.entry(key).or_insert_with(|| {
                    let mut buf = vec![[0.0f32; 4]; TILE_LEN];
                    render_group_over(&self.layers, key, &mut buf, &cx, None);
                    buf
                });
                let i = (sy.rem_euclid(TILE) * TILE + sx.rem_euclid(TILE)) as usize;
                out[yy * w + xx] = to_rgba8(from_f32(buf[i]));
            }
        }
        out
    }

    /// Сведённая плитка для показа: RGBA по 8 бит, 64×64.
    pub fn render_tile(&self, key: Key) -> Vec<u8> {
        self.render_tile_with(key, &self.display_render())
    }

    /// То же, с предрасчётом пачки (`display_render`).
    pub fn render_tile_with(&self, key: Key, r: &DisplayRender) -> Vec<u8> {
        // Пустая плитка: ни один видимый слой её не касается. Фон известен заранее, сведение
        // не нужно — на больших холстах это подавляющая часть плиток. Если включена
        // холстовая текстура «小p» (и её не просили пропустить для кэша слоёв), плитку
        // всё равно нужно провести через финальное наложение.
        if r.blank(self, key) && (r.skip_canvas_paper || !self.canvas_paper_active()) {
            let mut out = vec![0u8; TILE_LEN * 4];
            if r.blank.is_none() && r.skip_canvas_paper && self.display_transparent_with_paper() {
                // База для показа с «小p»: прозрачный пиксель, шашка и текстура — потом.
                return out;
            }
            if let Some(c) = r.blank {
                let c = to_rgba8(from_f32(c));
                for px in out.chunks_exact_mut(4) {
                    px.copy_from_slice(&c);
                }
            } else if !r.isolate_adjust && self.background.is_some() {
                let c = to_rgba8(from_f32(self.background_f32()));
                for px in out.chunks_exact_mut(4) {
                    px.copy_from_slice(&c);
                }
            } else {
                self.fill_display_bg(key, &mut out);
            }
            return out;
        }
        TILE_BUF.with(|slot| {
            let mut buf = std::mem::take(&mut *slot.borrow_mut());
            self.init_display_buf(key, r, &mut buf);
            let pt = prof::on();
            let t_tile = std::time::Instant::now();
            if r.line_art || self.prefix_split(self.layers.len()).is_some() {
                BASE_SCRATCH.with(|cell| {
                    let mut b = cell.borrow_mut();
                    b.clear();
                    b.extend_from_slice(&buf);
                    let t1 = std::time::Instant::now();
                    if pt {
                        prof::add(17, t1);
                    }
                    if r.line_art {
                        render_group_over_base(&self.layers, key, &mut buf, &r.cx, self.live_over.as_ref(), Some(&b[..]), r.gpu.as_deref());
                    } else {
                        self.render_stack_with_prefix(key, r, &b[..], &mut buf, self.live_over.as_ref(), r.gpu.as_deref());
                    }
                    if pt {
                        prof::add(2, t1);
                    }
                });
            } else {
                let t1 = std::time::Instant::now();
                render_group_over_base(&self.layers, key, &mut buf, &r.cx, self.live_over.as_ref(), None, r.gpu.as_deref());
                if pt {
                    prof::add(2, t1);
                }
            }
            let out = self.finish_display_tile(key, r, &mut buf);
            if pt {
                prof::V[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                prof::add_dur(1, t_tile.elapsed());
            }
            *slot.borrow_mut() = buf;
            out
        })
    }

    /// Прозрачный холст с холстовой текстурой «小p» без печатной бумаги: пиксели
    /// считаются прозрачными (текстура не должна ложиться на шашку), шашка показывается
    /// только при выводе на экран, уже под рисунком и текстурой.
    fn display_transparent_with_paper(&self) -> bool {
        self.canvas_paper_active() && self.background.is_none() && self.paper_backdrop().is_none()
    }

    /// Первый пиксель исходного буфера плитки (ровно то же, что `init_display_buf` кладёт
    /// в `buf[0]` — `below_hash` читает только его, не нужно заполнять все 64 КБ зря).
    fn display_base_pixel(&self, key: Key, r: &DisplayRender) -> [f32; 4] {
        if r.isolate_adjust {
            return r.paper.unwrap_or([0.0; 4]);
        }
        let bg = self.background_f32();
        if self.background.is_some() {
            return bg;
        }
        match self.paper_backdrop() {
            Some(p) => p,
            None => {
                if self.display_transparent_with_paper() {
                    [0.0; 4]
                } else {
                    self.display_bg(key.0 * TILE, key.1 * TILE)
                }
            }
        }
    }

    /// Исходное содержимое плитки до сведения: фон холста, бумага или прозрачная шашка.
    fn init_display_buf(&self, key: Key, r: &DisplayRender, buf: &mut Vec<[f32; 4]>) {
        buf.clear();
        buf.resize(TILE_LEN, [0.0; 4]);
        if r.isolate_adjust {
            buf.fill(r.paper.unwrap_or([0.0; 4]));
        } else {
            buf.fill(self.background_f32());
            if self.background.is_none() {
                // прозрачный холст: под печатными коррекциями это бумага, а не шашка —
                // иначе «линии» считали бы край по клеткам и рисовали бы их в холсте
                match self.paper_backdrop() {
                    Some(p) => buf.fill(p),
                    None => {
                        if self.display_transparent_with_paper() {
                            // «小p»: альфа сохраняется, шашка ляжет после текстуры
                            buf.fill([0.0; 4]);
                        } else {
                            for (i, b) in buf.iter_mut().enumerate() {
                                *b = self.display_bg(key.0 * TILE + i as i32 % TILE, key.1 * TILE + i as i32 / TILE);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Наложить шашку прозрачного холста под уже готовые пиксели (только для показа).
    fn composite_display_checker(&self, key: Key, buf: &mut [[f32; 4]]) {
        for (i, b) in buf.iter_mut().enumerate() {
            let bg = self.display_bg(key.0 * TILE + i as i32 % TILE, key.1 * TILE + i as i32 / TILE);
            composite_background(std::slice::from_mut(b), bg);
        }
    }

    /// Хвост показа плитки: бумага под изолированной коррекцией, холстовая текстура «小p»
    /// (после всей стопки и коррекций) и вывод RGBA по 8 бит.
    fn finish_rgba8(buf: &[[f32; 4]]) -> Vec<u8> {
        let mut out = vec![0u8; TILE_LEN * 4];
        let pt = prof::on();
        let t0 = std::time::Instant::now();
        #[cfg(target_arch = "x86_64")]
        let simd_done = crate::adjust_simd::rgba8_from_f32_tile(buf, &mut out);
        #[cfg(not(target_arch = "x86_64"))]
        let simd_done = false;
        if !simd_done {
            for (px, o) in buf.iter().zip(out.as_chunks_mut::<4>().0) {
                *o = to_rgba8(from_f32(*px));
            }
        }
        if pt {
            prof::add(16, t0);
        }
        out
    }

    /// Вывод плитки без копирования 64 КБ, когда хвост показа ничего не меняет:
    /// нет холстовой текстуры и либо нет изоляции, либо буфер полностью непрозрачен
    /// (тогда подкладка бумаги/шашки под него — тождество).
    fn finish_display_tile_ref(&self, key: Key, r: &DisplayRender, buf: &[[f32; 4]]) -> Vec<u8> {
        let canvas_fx = if r.skip_canvas_paper { None } else { self.canvas_paper_fx() };
        if canvas_fx.is_none() {
            let opaque = buf.iter().all(|p| p[3] >= 1.0);
            if !r.isolate_adjust || opaque {
                return Self::finish_rgba8(buf);
            }
        }
        let mut tmp = buf.to_vec();
        self.finish_display_tile(key, r, &mut tmp)
    }

    fn finish_display_tile(&self, key: Key, r: &DisplayRender, buf: &mut [[f32; 4]]) -> Vec<u8> {
        let canvas_fx = if r.skip_canvas_paper { None } else { self.canvas_paper_fx() };
        let canvas_on = self.canvas_paper_active();
        let transparent_paper = canvas_on && self.display_transparent_with_paper();
        if r.isolate_adjust {
            // Коррекция уже применена к рисунку; бумага ложится под него и не печатается.
            // Цветовой баланс не должен тонировать сам лист, поэтому бумага для показа
            // отделена от бумаги, которую видит краска (`r.paper`).
            match r.display_paper.or(r.paper) {
                Some(paper) => composite_background(buf, paper),
                None => {
                    // При «小p» на прозрачном холсте шашка — после наложения текстуры.
                    if !transparent_paper {
                        self.composite_display_checker(key, buf);
                    }
                }
            }
        }
        if let Some(fx) = &canvas_fx {
            fx.apply_f32_tile(buf, key.0 * TILE, key.1 * TILE);
            if transparent_paper {
                self.composite_display_checker(key, buf);
            }
        }
        Self::finish_rgba8(buf)
    }

    /// Показать пачку плиток. Если в стопке ровно один слой «линий» и есть видеокарта,
    /// работа идёт в три шага: (1) потоки сводят нижние стопки и собирают буферы с запасом,
    /// (2) все недостающие поля считаются ОДНОЙ пачкой на видеокарте, (3) потоки накладывают
    /// поля, досчитывают слои выше и выводят RGBA. Иначе — обычный `render_tile_with`.
    pub fn render_tiles_with(&self, keys: &[Key], r: &DisplayRender) -> Vec<Vec<u8>> {
        let t_all = std::time::Instant::now();
        let tp_time = std::env::var_os("PAINT_TP_TIME").is_some();
        let gpu = r.gpu.as_deref();
        let mut li_opt: Option<(usize, u8)> = None;
        if gpu.is_some() {
            let mut positions = self.layers.iter().enumerate().filter(|(_, l)| is_line_like(&r.cx, l)).map(|(i, _)| i);
            if let (Some(li), None) = (positions.next(), positions.next()) {
                let layer = &self.layers[li];
                match r.cx.adjust.as_ref().and_then(|m| m.get(&layer.uid)).or(layer.adjust.as_ref()) {
                    Some(crate::adjust::Adjust::LineArt(_)) => li_opt = Some((li, 0)),
                    Some(crate::adjust::Adjust::ChromaticAberration(_)) => li_opt = Some((li, 1)),
                    Some(crate::adjust::Adjust::Details(_)) => li_opt = Some((li, 2)),
                    _ => {}
                }
            }
        }
        let Some((li, kind)) = li_opt else {
            return crate::par::collect(keys.len(), |i| self.render_tile_with(keys[i], r));
        };
        let gpu = gpu.unwrap();
        if kind == 1 {
            return self.render_chroma_tiles(keys, r, li, gpu);
        }
        if kind == 2 {
            return self.render_details_tiles(keys, r, li, gpu);
        }
        // Предварительный проход: нижняя стопка каждой нужной плитки (своих плиток пачки и
        // их восьми соседей) считается ровно один раз и кладётся в кэш по отпечатку
        // содержимого. Без него потоки подготовки одновременно просили одних и тех же
        // соседей, пересчитывали их по нескольку раз и ждали друг друга на `below_neighbor`.
        {
            let over = self.live_over.as_ref();
            let gpu = r.gpu.as_deref();
            let split = self.prefix_split(li);
            let mut own: Vec<Key> = keys.to_vec();
            own.sort_unstable();
            own.dedup();
            let own_set: std::collections::HashSet<Key> = own.iter().copied().collect();
            let mut extra: Vec<Key> = Vec::new();
            {
                let mut seen: std::collections::HashSet<Key> = own_set.clone();
                for k in &own {
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nk = (k.0 + dx, k.1 + dy);
                            if seen.insert(nk) {
                                extra.push(nk);
                            }
                        }
                    }
                }
            }
            crate::par::for_each(&mut own, |k| {
                if r.blank(self, *k) {
                    return;
                }
                let mut base: Vec<[f32; 4]> = Vec::with_capacity(TILE_LEN);
                self.init_display_buf(*k, r, &mut base);
                let _ = self.lower_stack_for_tile(*k, r, li, &base, over, gpu);
            });
            // Соседи вне пачки: фон под стопкой одинаков для всех плиток, когда холст
            // изолирован коррекцией или задан цвет фона; иначе (шашка прозрачного холста)
            // не прогреваем — подготовка посчитает их сама, как раньше.
            if !extra.is_empty() && (r.isolate_adjust || self.background.is_some()) {
                let mut base0: Vec<[f32; 4]> = Vec::with_capacity(TILE_LEN);
                let first = own.first().copied().unwrap_or((0, 0));
                self.init_display_buf(first, r, &mut base0);
                let layers = &self.layers;
                let cx = &r.cx;
                crate::par::for_each(&mut extra, |nk| {
                    let nk = *nk;
                    let Some(h) = cx.below_hash_memo(&layers[..li], nk, &base0, over) else {
                        return;
                    };
                    if below_get(nk, h).is_some() {
                        return;
                    }
                    below_neighbor(nk, h, || {
                        compute_below_with_split(layers, li, split, nk, &base0, cx, over, gpu)
                    });
                });
            }
        }
        let t_p1 = std::time::Instant::now();
        let mut slots: Vec<TileSlot> = crate::par::collect(keys.len(), |i| TileSlot {
            key: keys[i],
            prep: self.prepare_line_art(keys[i], r, li),
            out: None,
        });
        let d_p1 = t_p1.elapsed();
        let t_p2 = std::time::Instant::now();
        let use_gpu_batch = std::env::var_os("PAINT_FIELD_CPU").is_none();
        let pending: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.prep.as_ref().and_then(|p| p.field.is_none().then_some(i)))
            .collect();
        if use_gpu_batch && !pending.is_empty() {
            let queries: Vec<FieldQuery<'_>> = pending
                .iter()
                .map(|&i| {
                    let p = slots[i].prep.as_ref().unwrap();
                    let padded = &p.padded.as_ref().expect("поле без буфера с запасом").0;
                    FieldQuery { padded, pw: LA_PW, ph: LA_PW, ox: LA_PAD, oy: LA_PAD, w: TILE as usize, h: TILE as usize, thickness: p.thickness }
                })
                .collect();
            let mut res = gpu.field_many(&queries);
            for (k, &i) in pending.iter().enumerate() {
                if let Some(f) = res.get_mut(k).and_then(|x| x.take()) {
                    if f.len() == TILE_LEN {
                        let f = std::sync::Arc::new(f);
                        let key = slots[i].key;
                        if let Some(p) = slots[i].prep.as_mut() {
                            field_put(p.uid, p.thickness, key, p.ph, f.clone());
                            p.field = Some(f);
                            p.padded = None;
                        }
                    }
                }
            }
        }
        let d_p2 = t_p2.elapsed();
        let n_pending = pending.len();
        let t_p3 = std::time::Instant::now();
        crate::par::for_each(&mut slots, |s| {
            s.out = Some(match s.prep.take() {
                Some(p) => self.finish_line_art(s.key, r, p),
                None => self.render_tile_with(s.key, r),
            });
        });
        if tp_time {
            let d_all = t_all.elapsed();
            eprintln!(
                "twophase tiles={} pend={} p1={:.2}ms p2={:.2}ms p3={:.2}ms all={:.2}ms",
                keys.len(),
                n_pending,
                d_p1.as_secs_f64() * 1000.0,
                d_p2.as_secs_f64() * 1000.0,
                t_p3.elapsed().as_secs_f64() * 1000.0,
                d_all.as_secs_f64() * 1000.0
            );
        }
        slots.into_iter().map(|s| s.out.unwrap_or_default()).collect()
    }

    /// Пачечный показ для слоя «Детали»: как у «色差», но сначала прогреваются нижние
    /// стопки соседей в радиусе выборки, чтобы подготовка плиток не считала их повторно.
    fn render_details_tiles(&self, keys: &[Key], r: &DisplayRender, li: usize, gpu: &dyn LineArtFieldGpu) -> Vec<Vec<u8>> {
        let t_all = std::time::Instant::now();
        let tp_time = std::env::var_os("PAINT_TP_TIME").is_some();
        // Отпечатки всех соседей — один раз и параллельно, без повторного хэширования
        // одних и тех же плиток из потоков подготовки и без сведения стеков соседей
        // (последнее нужно только при промахе поля и делается лениво ниже).
        let t_w0 = std::time::Instant::now();
        if r.cx.memo.is_some() {
            let reach = crate::adjust::details_field_margin(r.cx.size).max(1);
            let n = (reach + TILE - 1) / TILE;
            self.warm_details_hashes(keys, r, li, n);
        }
        let warm_ms = t_w0.elapsed().as_secs_f64() * 1000.0;
        let t_p1 = std::time::Instant::now();
        let mut slots: Vec<DetailsSlot> = crate::par::collect(keys.len(), |i| DetailsSlot {
            key: keys[i],
            prep: self.prepare_details(keys[i], r, li),
            out: None,
        });
        let d_p1 = t_p1.elapsed();
        let t_p2 = std::time::Instant::now();
        let pending: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.prep.as_ref().and_then(|p| (p.result.is_none() && p.field.is_none()).then_some(i)))
            .collect();
        if !pending.is_empty() {
            let paper = [r.cx.paper[0], r.cx.paper[1], r.cx.paper[2]];
            let queries: Vec<DetailsQuery<'_>> = pending
                .iter()
                .map(|&i| {
                    let p = slots[i].prep.as_ref().unwrap();
                    let padded = p.padded.as_deref().expect("Детали без плоскости яркости");
                    DetailsQuery { padded, pw: p.pw, ph: p.pw, pad: p.pad, key: p.key, canvas: r.cx.size, paper }
                })
                .collect();
            let mut res = gpu.details_field_many(&queries);
            drop(queries);
            let uid = self.layers[li].uid;
            for (k, &i) in pending.iter().enumerate() {
                let Some(p) = slots[i].prep.as_mut() else { continue };
                let padded = &p.padded.as_ref().expect("Детали без плоскости яркости");
                let field = match res.get_mut(k).and_then(|x| x.take()) {
                    Some(v) if v.len() == TILE_LEN => v,
                    _ => crate::adjust_fx::details_field_from_luma(padded, p.pw, p.pad, r.cx.size),
                };
                let arc = std::sync::Arc::new(field);
                details_field_put(uid, p.key, r.cx.size, paper, p.content_token, arc.clone());
                p.field = Some(arc);
                p.padded = None;
            }
        }
        let d_p2 = t_p2.elapsed();
        let n_pending = pending.len();
        let t_p3 = std::time::Instant::now();
        crate::par::for_each(&mut slots, |s| {
            s.out = Some(match s.prep.take() {
                Some(p) => self.finish_details(s.key, r, p),
                None => self.render_tile_with(s.key, r),
            });
        });
        if tp_time {
            eprintln!(
                "detailsbatch tiles={} pend={} warm={:.2}ms p1={:.2}ms p2={:.2}ms p3={:.2}ms all={:.2}ms",
                keys.len(),
                n_pending,
                warm_ms,
                d_p1.as_secs_f64() * 1000.0,
                d_p2.as_secs_f64() * 1000.0,
                t_p3.elapsed().as_secs_f64() * 1000.0,
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }
        slots.into_iter().map(|s| s.out.unwrap_or_default()).collect()
    }

    /// Заполняет памятку отпечатков нижней стопки для всех плиток в радиусе запаса вокруг
    /// запрошенных: каждая соседняя плитка хэшируется ровно один раз за проход.
    fn warm_details_hashes(&self, keys: &[Key], r: &DisplayRender, li: usize, n: i32) {
        let over = self.live_over.as_ref();
        let mut all: Vec<Key> = Vec::with_capacity(keys.len() * 4);
        let mut seen: std::collections::HashSet<Key> = std::collections::HashSet::with_capacity(keys.len() * 4);
        for &k in keys {
            for dy in -n..=n {
                for dx in -n..=n {
                    let nk = (k.0 + dx, k.1 + dy);
                    if seen.insert(nk) {
                        all.push(nk);
                    }
                }
            }
        }
        let layers = &self.layers;
        let cx = &r.cx;
        crate::par::for_each(&mut all, |k| {
            let k = *k;
            if r.blank(self, k) {
                return;
            }
            let mut base: Vec<[f32; 4]> = Vec::with_capacity(TILE_LEN);
            self.init_display_buf(k, r, &mut base);
            let _ = cx.below_hash_memo(&layers[..li], k, &base, over);
        });
    }

    fn prewarm_spatial_neighbors(&self, keys: &[Key], r: &DisplayRender, li: usize, n: i32, gpu: &dyn LineArtFieldGpu) {
        let over = self.live_over.as_ref();
        let split = self.prefix_split(li);
        let mut own: Vec<Key> = keys.to_vec();
        own.sort_unstable();
        own.dedup();
        let own_set: std::collections::HashSet<Key> = own.iter().copied().collect();
        let mut extra: Vec<Key> = Vec::new();
        {
            let mut seen: std::collections::HashSet<Key> = own_set;
            for k in &own {
                for dy in -n..=n {
                    for dx in -n..=n {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nk = (k.0 + dx, k.1 + dy);
                        if seen.insert(nk) {
                            extra.push(nk);
                        }
                    }
                }
            }
        }
        let gpu = Some(gpu);
        crate::par::for_each(&mut own, |k| {
            if r.blank(self, *k) {
                return;
            }
            let mut base: Vec<[f32; 4]> = Vec::with_capacity(TILE_LEN);
            self.init_display_buf(*k, r, &mut base);
            let _ = self.lower_stack_for_tile(*k, r, li, &base, over, gpu);
        });
        if !extra.is_empty() && (r.isolate_adjust || self.background.is_some()) {
            let mut base0: Vec<[f32; 4]> = Vec::with_capacity(TILE_LEN);
            let first = own.first().copied().unwrap_or((0, 0));
            self.init_display_buf(first, r, &mut base0);
            let layers = &self.layers;
            let cx = &r.cx;
            crate::par::for_each(&mut extra, |nk| {
                let nk = *nk;
                let Some(h) = cx.below_hash_memo(&layers[..li], nk, &base0, over) else {
                    return;
                };
                if below_get(nk, h).is_some() {
                    return;
                }
                below_neighbor(nk, h, || {
                    compute_below_with_split(layers, li, split, nk, &base0, cx, over, gpu)
                });
            });
        }
    }

    /// Нижняя стопка и base для «Деталей» с дешёвым попаданием в кэш по одному пикселю
    /// (полный base-буфер 64 КБ заполняется только при промахе или если он нужен слоям выше).
    #[allow(clippy::too_many_arguments)]
    fn details_stack_arc(
        &self,
        key: Key,
        r: &DisplayRender,
        li: usize,
        base_px: &[[f32; 4]],
        over: Option<&LiveOver>,
        gpu: Option<&dyn LineArtFieldGpu>,
        plain_top: bool,
    ) -> (std::sync::Arc<Vec<[f32; 4]>>, Vec<[f32; 4]>) {
        if self.prefix_split(li).is_none() {
            let cached = r
                .cx
                .below_hash_memo(&self.layers[..li], key, base_px, over)
                .and_then(|h| below_get(key, h));
            if let Some(arc) = cached {
                let base = if plain_top && self.layers[li + 1..].is_empty() {
                    Vec::new()
                } else {
                    let mut b = Vec::with_capacity(TILE_LEN);
                    self.init_display_buf(key, r, &mut b);
                    b
                };
                return (arc, base);
            }
        }
        let mut base = Vec::with_capacity(TILE_LEN);
        self.init_display_buf(key, r, &mut base);
        let arc = self.lower_stack_arc_for_tile(key, r, li, &base, over, gpu);
        (arc, base)
    }

    fn prepare_details(&self, key: Key, r: &DisplayRender, li: usize) -> Option<DetailsPrep> {
        if r.blank(self, key) {
            return None;
        }
        let layer = &self.layers[li];
        let details = match r.cx.adjust.as_ref().and_then(|m| m.get(&layer.uid)).or(layer.adjust.as_ref()) {
            Some(crate::adjust::Adjust::Details(d)) => *d,
            _ => return None,
        };
        if details.is_identity() {
            return None;
        }
        let pt = prof::on();
        let over = self.live_over.as_ref();
        let gpu = r.gpu.as_deref();
        let pad_px = details.reach(r.cx.size);
        let paper = [r.cx.paper[0], r.cx.paper[1], r.cx.paper[2]];
        let base_px = [self.display_base_pixel(key, r)];
        let plain_top = layer.mask.is_none() && layer.mode == crate::blend::BlendMode::Normal && layer.opacity == 1.0 && self.layers[li + 1..].is_empty();
        // Сначала пробуем отпечаток по готовым отпечаткам соседей: при перетаскивании
        // ползунков (параметры не входят в ключ поля) буфер с запасом вообще не собирается.
        let sig = details_content_sig(&self.layers, li, key, &base_px, &r.cx, over, pad_px);
        let mut content_token = sig;
        if let Some(tok) = sig {
            let ckey = details_key_of(layer.uid, &details, key, &r.cx, tok);
            if let Some(v) = details_get(&ckey) {
                return Some(DetailsPrep {
                    li, key, details, ckey, content_token: tok, pad: 0, pw: 0,
                    buf: std::sync::Arc::new(Vec::new()), base: Vec::new(),
                    result: Some(v), field: None, padded: None,
                });
            }
            if let Some(f) = details_field_get(layer.uid, key, r.cx.size, paper, tok) {
                let (buf, base) = self.details_stack_arc(key, r, li, &base_px, over, gpu, plain_top);
                return Some(DetailsPrep {
                    li, key, details, ckey, content_token: tok, pad: 0, pw: 0, buf, base,
                    result: None, field: Some(f), padded: None,
                });
            }
        }
        let mut base: Vec<[f32; 4]> = Vec::with_capacity(TILE_LEN);
        self.init_display_buf(key, r, &mut base);
        let buf = self.lower_stack_arc_for_tile(key, r, li, &base, over, gpu);
        let split = self.prefix_split(li);
        let (padbuf, pad, pw) = details_padded(&self.layers, li, split, key, &buf, &base, &details, &r.cx, over, gpu, pt);
        let tok = match content_token {
            Some(t) => t,
            None => {
                let h = hpadded(&padbuf.0);
                content_token = Some(h);
                h
            }
        };
        let ckey = details_key_of(layer.uid, &details, key, &r.cx, tok);
        if let Some(v) = details_get(&ckey) {
            return Some(DetailsPrep { li, key, details, ckey, content_token: tok, pad, pw, buf, base, result: Some(v), field: None, padded: None });
        }
        if let Some(f) = details_field_get(layer.uid, key, r.cx.size, paper, tok) {
            return Some(DetailsPrep { li, key, details, ckey, content_token: tok, pad, pw, buf, base, result: None, field: Some(f), padded: None });
        }
        let luma = crate::adjust_fx::details_build_luma(&padbuf.0, pw, pad, key, r.cx.size, paper);
        Some(DetailsPrep { li, key, details, ckey, content_token: tok, pad, pw, buf, base, result: None, field: None, padded: Some(luma) })
    }

    fn finish_details(&self, key: Key, r: &DisplayRender, mut p: DetailsPrep) -> Vec<u8> {
        let pt = prof::on();
        let layer = &self.layers[p.li];
        let paper = [r.cx.paper[0], r.cx.paper[1], r.cx.paper[2]];
        let plain_layer = layer.mask.is_none() && layer.mode == crate::blend::BlendMode::Normal && layer.opacity == 1.0;
        let no_above = p.li + 1 == self.layers.len();
        if (!plain_layer || !no_above) && (p.buf.is_empty() || p.base.is_empty()) {
            let over = self.live_over.as_ref();
            let gpu = r.gpu.as_deref();
            if p.base.is_empty() {
                let mut b = Vec::with_capacity(TILE_LEN);
                self.init_display_buf(key, r, &mut b);
                p.base = b;
            }
            if p.buf.is_empty() {
                p.buf = self.lower_stack_arc_for_tile(key, r, p.li, &p.base, over, gpu);
            }
        }
        let adjusted = match p.result.take() {
            Some(v) => DetailsAdjusted::Shared(v),
            None => {
                if let Some(v) = details_get(&p.ckey) {
                    DetailsAdjusted::Shared(v)
                } else {
                    let field = match p.field.take() {
                        Some(f) => f,
                        None => {
                            let luma = p.padded.take().expect("Детали без плоскости яркости");
                            if let Some(f) = details_field_get(layer.uid, key, r.cx.size, paper, p.content_token) {
                                f
                            } else {
                                let f = std::sync::Arc::new(crate::adjust_fx::details_field_from_luma(
                                    &luma, p.pw, p.pad, r.cx.size,
                                ));
                                details_field_put(layer.uid, key, r.cx.size, paper, p.content_token, f.clone());
                                f
                            }
                        }
                    };
                    // Результат для новых параметров переиспользует буфер прошлого кадра этой плитки:
                    // при перетаскивании ползунка нет аллокаций 64 КБ, а повторный показ с теми же
                    // параметрами сразу попадает в кэш.
                    let mut a = details_take_buffer(&p.ckey);
                    a.clear();
                    a.extend_from_slice(p.buf.as_slice());
                    crate::adjust_fx::details_combine_tile(&mut a, p.buf.as_slice(), &field, key, r.cx.size, &p.details);
                    let v = std::sync::Arc::new(a);
                    details_put(p.ckey, v.clone());
                    DetailsAdjusted::Shared(v)
                }
            }
        };
        let a = adjusted.as_slice();
        if plain_layer && no_above {
            return self.finish_display_tile_ref(key, r, a);
        }
        if plain_layer {
            let mut buf = a.to_vec();
            render_group_over_base(
                &self.layers[p.li + 1..],
                key,
                &mut buf,
                &r.cx,
                self.live_over.as_ref(),
                Some(&p.base),
                r.gpu.as_deref(),
            );
            return self.finish_display_tile(key, r, &mut buf);
        }
        let mut buf = p.buf.as_slice().to_vec();
        apply_chroma_layer(layer, key, &mut buf, a, pt);
        render_group_over_base(
            &self.layers[p.li + 1..],
            key,
            &mut buf,
            &r.cx,
            self.live_over.as_ref(),
            Some(&p.base),
            r.gpu.as_deref(),
        );
        self.finish_display_tile(key, r, &mut buf)
    }

    /// Пачечный показ для слоя «色差»: (1) параллельно собираем буферы с запасом (нижние
    /// стопки и соседи берутся из кэша по отпечатку), (2) все недостающие результаты
    /// считаются ОДНОЙ пачкой на видеокарте, (3) параллельно накладываем результат,
    /// досчитываем слои выше и выводим RGBA.
    fn render_chroma_tiles(&self, keys: &[Key], r: &DisplayRender, li: usize, gpu: &dyn LineArtFieldGpu) -> Vec<Vec<u8>> {
        let t_all = std::time::Instant::now();
        let tp_time = std::env::var_os("PAINT_TP_TIME").is_some();
        let t_p1 = std::time::Instant::now();
        let mut slots: Vec<ChromaSlot> = crate::par::collect(keys.len(), |i| ChromaSlot {
            key: keys[i],
            prep: self.prepare_chroma(keys[i], r, li),
            out: None,
        });
        let d_p1 = t_p1.elapsed();
        let t_p2 = std::time::Instant::now();
        let pending: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.prep.as_ref().and_then(|p| p.result.is_none().then_some(i)))
            .collect();
        if !pending.is_empty() {
            let queries: Vec<ChromaQuery<'_>> = pending
                .iter()
                .map(|&i| {
                    let p = slots[i].prep.as_ref().unwrap();
                    let padded = &p.padded.as_ref().expect("色差 без буфера с запасом").0;
                    ChromaQuery {
                        padded,
                        pw: p.pw,
                        ph: p.pw,
                        pad: p.pad,
                        key: p.key,
                        canvas: r.cx.size,
                        paper: [r.cx.paper[0], r.cx.paper[1], r.cx.paper[2]],
                        ca: p.ca,
                    }
                })
                .collect();
            let mut res = gpu.chromatic_many(&queries);
            drop(queries);
            for (k, &i) in pending.iter().enumerate() {
                if let Some(v) = res.get_mut(k).and_then(|x| x.take()) {
                    if v.len() == TILE_LEN {
                        let arc = std::sync::Arc::new(v);
                        if let Some(p) = slots[i].prep.as_mut() {
                            chroma_put(p.ckey, arc.clone());
                            p.result = Some(arc);
                            if let Some(sig) = p.ring_sig {
                                if let Some(pad) = p.padded.take() {
                                    chroma_ring_put(p.key, sig, pad);
                                }
                            } else {
                                p.padded = None;
                            }
                        }
                    }
                }
            }
        }
        let d_p2 = t_p2.elapsed();
        let n_pending = pending.len();
        let t_p3 = std::time::Instant::now();
        crate::par::for_each(&mut slots, |s| {
            s.out = Some(match s.prep.take() {
                Some(p) => self.finish_chroma(s.key, r, p),
                None => self.render_tile_with(s.key, r),
            });
        });
        if tp_time {
            eprintln!(
                "chromabatch tiles={} pend={} p1={:.2}ms p2={:.2}ms p3={:.2}ms all={:.2}ms",
                keys.len(),
                n_pending,
                d_p1.as_secs_f64() * 1000.0,
                d_p2.as_secs_f64() * 1000.0,
                t_p3.elapsed().as_secs_f64() * 1000.0,
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }
        slots.into_iter().map(|s| s.out.unwrap_or_default()).collect()
    }

    fn prepare_chroma(&self, key: Key, r: &DisplayRender, li: usize) -> Option<ChromaPrep> {
        if r.blank(self, key) {
            return None;
        }
        let layer = &self.layers[li];
        let ca = match r.cx.adjust.as_ref().and_then(|m| m.get(&layer.uid)).or(layer.adjust.as_ref()) {
            Some(crate::adjust::Adjust::ChromaticAberration(ca)) => *ca,
            _ => return None,
        };
        let pt = prof::on();
        let mut base: Vec<[f32; 4]> = Vec::with_capacity(TILE_LEN);
        self.init_display_buf(key, r, &mut base);
        let over = self.live_over.as_ref();
        let gpu = r.gpu.as_deref();
        let buf = self.lower_stack_for_tile(key, r, li, &base, over, gpu);
        let split = self.prefix_split(li);
        let (padbuf, pad, pw, ring_sig) = chroma_padded(&self.layers, li, split, key, &buf, &base, &ca, &r.cx, over, gpu, pt);
        let t_ph = std::time::Instant::now();
        let ph = hpadded(&padbuf.0);
        if pt {
            prof::add(13, t_ph);
        }
        let ckey = chroma_key_of(layer.uid, &ca, key, &r.cx, ph);
        if let Some(v) = chroma_get(&ckey) {
            if let Some(s) = ring_sig {
                chroma_ring_put(key, s, padbuf);
            }
            return Some(ChromaPrep { li, key, ca, ckey, pad, pw, buf, base, result: Some(v), padded: None, ring_sig: None });
        }
        Some(ChromaPrep { li, key, ca, ckey, pad, pw, buf, base, result: None, padded: Some(padbuf), ring_sig })
    }

    fn finish_chroma(&self, key: Key, r: &DisplayRender, mut p: ChromaPrep) -> Vec<u8> {
        let pt = prof::on();
        let layer = &self.layers[p.li];
        let adjusted = match p.result.take() {
            Some(v) => v,
            None => {
                let padded = p.padded.take().expect("色差 без буфера с запасом");
                let mut a = p.buf.clone();
                crate::adjust_fx::chromatic_apply(
                    &mut a,
                    &padded.0,
                    p.pw,
                    p.pad,
                    key,
                    r.cx.size,
                    [r.cx.paper[0], r.cx.paper[1], r.cx.paper[2]],
                    &p.ca,
                );
                if let Some(sig) = p.ring_sig {
                    chroma_ring_put(key, sig, padded);
                }
                let v = std::sync::Arc::new(a);
                chroma_put(p.ckey, v.clone());
                v
            }
        };
        apply_chroma_layer(layer, key, &mut p.buf, &adjusted, pt);
        render_group_over_base(
            &self.layers[p.li + 1..],
            key,
            &mut p.buf,
            &r.cx,
            self.live_over.as_ref(),
            Some(&p.base),
            r.gpu.as_deref(),
        );
        self.finish_display_tile(key, r, &mut p.buf)
    }

    /// То же, что `lower_stack_for_tile`, но на попадании в кэш возвращает общий `Arc` без
/// копирования 64 КБ: «Детали» читают нижнюю стопку только как основу для combine.
    fn lower_stack_arc_for_tile(
        &self,
        key: Key,
        r: &DisplayRender,
        li: usize,
        base: &[[f32; 4]],
        over: Option<&LiveOver>,
        gpu: Option<&dyn LineArtFieldGpu>,
    ) -> std::sync::Arc<Vec<[f32; 4]>> {
        if let Some(k) = self.prefix_split(li) {
            if let Some(mut b) = self.cached_prefix_stack(key, r, k, base, over, gpu) {
                render_group_over_base(&self.layers[k..li], key, &mut b, &r.cx, over, None, gpu);
                let arc = std::sync::Arc::new(b);
                if let Some(h) = r.cx.below_hash_memo(&self.layers[..li], key, base, over) {
                    if below_get(key, h).is_none() {
                        below_put(key, h, arc.clone());
                    }
                }
                return arc;
            }
        }
        let own_hash = r.cx.below_hash_memo(&self.layers[..li], key, base, over);
        if let Some(v) = own_hash.and_then(|h| below_get(key, h)) {
            return v;
        }
        let mut b = base.to_vec();
        fill_below_for_tile(&self.layers, li, key, base, &mut b, &r.cx, over, gpu);
        let arc = std::sync::Arc::new(b);
        if let Some(h) = own_hash {
            below_put(key, h, arc.clone());
        }
        arc
    }

    /// Нижняя стопка плитки до пространственной коррекции (слоя «линий»/«色差»).
    /// Сначала смотрим готовое в кэше по отпечатку содержимого: соседняя плитка могла
    /// быть уже сведена в прошлой пачке, тогда не пересчитываем 6–8 слоёв заново.
    fn lower_stack_for_tile(
        &self,
        key: Key,
        r: &DisplayRender,
        li: usize,
        base: &[[f32; 4]],
        over: Option<&LiveOver>,
        gpu: Option<&dyn LineArtFieldGpu>,
    ) -> Vec<[f32; 4]> {
        // Слой, который сейчас меняет штрих, исключаем из кэшируемой нижней части:
        // всё, что под ним, от мазка к мазку не меняется и берётся готовым по отпечатку.
        if let Some(k) = self.prefix_split(li) {
            if let Some(mut b) = self.cached_prefix_stack(key, r, k, base, over, gpu) {
                render_group_over_base(&self.layers[k..li], key, &mut b, &r.cx, over, None, gpu);
                if let Some(h) = r.cx.below_hash_memo(&self.layers[..li], key, base, over) {
                    if below_get(key, h).is_none() {
                        below_put(key, h, std::sync::Arc::new(b.clone()));
                    }
                }
                return b;
            }
        }
        let own_hash = r.cx.below_hash_memo(&self.layers[..li], key, base, over);
        let cached = own_hash.and_then(|h| below_get(key, h));
        match cached {
            Some(v) => {
                let mut b = Vec::with_capacity(TILE_LEN);
                b.extend_from_slice(&v);
                b
            }
            None => {
                let mut b = base.to_vec();
                fill_below_for_tile(&self.layers, li, key, base, &mut b, &r.cx, over, gpu);
                if let Some(h) = own_hash {
                    below_put(key, h, std::sync::Arc::new(b.clone()));
                }
                b
            }
        }
    }

    /// Индекс слоя, который сейчас меняется живым штрихом (и который можно не
    /// включать в кэшируемую нижнюю часть стопки `layers[..limit]`).
    fn prefix_split(&self, limit: usize) -> Option<usize> {
        static ONCE: std::sync::Once = std::sync::Once::new();
        if std::env::var_os("PAINT_CACHE_DBG").is_some() {
            ONCE.call_once(|| {
                eprintln!("cache_dbg layers={} limit={} live_uid={:?}", self.layers.len(), limit, self.last_live_uid);
                for (i, l) in self.layers.iter().enumerate() {
                    eprintln!(
                        "cache_dbg L{i} uid={} vis={} op={} adj={} clip={} child={} style={} fx={} paper={} vec={} mask={}",
                        l.uid, l.visible, l.opacity, l.adjust.is_some(), l.clipping, l.children.is_some(), l.styles.is_some(), l.effect.is_some(), l.paper.as_ref().is_some_and(|p| p.enabled), l.vector.is_some(), l.mask.is_some()
                    );
                }
            });
        }
        let uid = self.last_live_uid?;
        let k = self.layers.iter().position(|l| l.uid == uid)?;
        (k > 0 && k < limit).then_some(k)
    }

    /// Готовая нижняя стопка `layers[..k]` по отпечатку (кэш общий с нижележащими
    /// стопками слоёв «линий»/«色差»; ключ — отпечаток содержимого).
    fn cached_prefix_stack(
        &self,
        key: Key,
        r: &DisplayRender,
        k: usize,
        base: &[[f32; 4]],
        over: Option<&LiveOver>,
        gpu: Option<&dyn LineArtFieldGpu>,
    ) -> Option<Vec<[f32; 4]>> {
        let phash = r.cx.below_hash_memo(&self.layers[..k], key, base, over)?;
        let arc = match below_get(key, phash) {
            Some(v) => v,
            None => {
                let compute = || -> std::sync::Arc<Vec<[f32; 4]>> {
                    let mut fresh = base.to_vec();
                    render_group_over_base(&self.layers[..k], key, &mut fresh, &r.cx, over, None, gpu);
                    std::sync::Arc::new(fresh)
                };
                below_neighbor(key, phash, compute)
            }
        };
        let mut b = Vec::with_capacity(TILE_LEN);
        b.extend_from_slice(&arc);
        Some(b)
    }

    /// Сведение обычной стопки (без пространственных коррекций) с кэшем нижней части
    /// под слоем, который меняет текущий штрих.
    fn render_stack_with_prefix(
        &self,
        key: Key,
        r: &DisplayRender,
        base: &[[f32; 4]],
        buf: &mut [[f32; 4]],
        over: Option<&LiveOver>,
        gpu: Option<&dyn LineArtFieldGpu>,
    ) {
        if let Some(k) = self.prefix_split(self.layers.len()) {
            if let Some(b) = self.cached_prefix_stack(key, r, k, base, over, gpu) {
                buf.copy_from_slice(&b);
                render_group_over_base(&self.layers[k..], key, buf, &r.cx, over, None, gpu);
                return;
            }
        }
        render_group_over_base(&self.layers, key, buf, &r.cx, over, None, gpu);
    }

    /// Шаг 1 двухфазного показа: нижняя стопка плитки, буфер с запасом и (если уже в кеше)
    /// готовое поле. `None` — плитку считает обычный `render_tile_with` (пустая и т. п.).
    fn prepare_line_art(&self, key: Key, r: &DisplayRender, li: usize) -> Option<LineArtPrep> {
        if r.blank(self, key) {
            return None;
        }
        let layer = &self.layers[li];
        let la = match r.cx.adjust.as_ref().and_then(|m| m.get(&layer.uid)).or(layer.adjust.as_ref()) {
            Some(crate::adjust::Adjust::LineArt(la)) => la,
            _ => return None,
        };
        let t_start = std::time::Instant::now();
        let pt = prof::on();
        let mut base: Vec<[f32; 4]> = Vec::with_capacity(TILE_LEN);
        self.init_display_buf(key, r, &mut base);
        let over = self.live_over.as_ref();
        let gpu = r.gpu.as_deref();
        let t1 = std::time::Instant::now();
        let buf = self.lower_stack_for_tile(key, r, li, &base, over, gpu);
        if pt {
            prof::add(2, t1);
        }
        let split = self.prefix_split(li);
        let (padbuf, ph) = line_art_padded(&self.layers, li, split, key, &buf, &base, &r.cx, over, gpu, pt);
        let field = field_get(layer.uid, la.thickness, key, ph);
        let padded = if field.is_some() { None } else { Some(padbuf) };
        Some(LineArtPrep { li, uid: layer.uid, thickness: la.thickness, ph, buf, base, field, padded, t_start })
    }

    /// Шаг 3 двухфазного показа: наложить поле «линий», досчитать слои выше и вывести RGBA.
    fn finish_line_art(&self, key: Key, r: &DisplayRender, mut p: LineArtPrep) -> Vec<u8> {
        let pt = prof::on();
        let layer = &self.layers[p.li];
        let la = match r.cx.adjust.as_ref().and_then(|m| m.get(&layer.uid)).or(layer.adjust.as_ref()) {
            Some(crate::adjust::Adjust::LineArt(la)) => la,
            _ => return self.render_tile_with(key, r),
        };
        let field = match p.field.take() {
            Some(f) => f,
            None => {
                let padded = p.padded.take().expect("поле «линий» без буфера с запасом");
                let t_f = std::time::Instant::now();
                let f = crate::adjust_fx::line_art_field(&padded.0, LA_PW, LA_PW, LA_PAD, LA_PAD, TILE as usize, TILE as usize, la.thickness);
                let f = std::sync::Arc::new(f);
                field_put(p.uid, la.thickness, key, p.ph, f.clone());
                if pt {
                    prof::V[22].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    prof::add(7, t_f);
                }
                f
            }
        };
        apply_line_art_layer(layer, la, key, &mut p.buf, &field, pt);
        let t1 = std::time::Instant::now();
        render_group_over_base(&self.layers[p.li + 1..], key, &mut p.buf, &r.cx, self.live_over.as_ref(), Some(&p.base), r.gpu.as_deref());
        if pt {
            prof::add(2, t1);
        }
        let out = self.finish_display_tile(key, r, &mut p.buf);
        if pt {
            prof::V[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            prof::add_dur(1, p.t_start.elapsed());
        }
        out
    }

    /// Точка фона прозрачного холста — RGBA по 8 бит, как её выводит `render_tile`.
    fn display_bg_rgba(&self, x: i32, y: i32) -> [u8; 4] {
        to_rgba8(from_f32(self.display_bg(x, y)))
    }

    /// Плитка пустого прозрачного холста: шашка клетками 16 px без пересчёта на пиксель.
    fn fill_display_bg(&self, key: Key, out: &mut [u8]) {
        let (x0, y0) = (key.0 * TILE, key.1 * TILE);
        let mut row = [[0u8; 4]; 4];
        let mut o = 0;
        for y in 0..TILE {
            if y & 15 == 0 {
                for (bx, c) in row.iter_mut().enumerate() {
                    *c = self.display_bg_rgba(x0 + bx as i32 * 16, y0 + y);
                }
            }
            for c in &row {
                for _ in 0..16 {
                    out[o..o + 4].copy_from_slice(c);
                    o += 4;
                }
            }
        }
    }

    /// Ни один видимый слой не задевает плитку (включая стили и коррекцию).
    fn layers_touch(&self, key: Key) -> bool {
        fn walk(layers: &[Layer], key: Key) -> bool {
            layers.iter().any(|l| l.visible && l.opacity > 0.0 && touches(l, key))
        }
        walk(&self.layers, key)
    }

    /// То же, но слои коррекции не считаются: пустая плитка под коррекцией — это бумага
    /// (см. `blank_color`), её можно положить без сведения.
    fn layers_paint_touch(&self, key: Key) -> bool {
        fn walk(layers: &[Layer], key: Key) -> bool {
            layers.iter().filter(|l| l.visible && l.opacity > 0.0).any(|l| match &l.children {
                Some(children) => walk(children, key),
                None if l.adjust.is_some() => false,
                None => touches(l, key),
            })
        }
        walk(&self.layers, key)
    }

    /// Помещается ли сведение всего холста в память одним буфером (до 30000×30000, 3,6 ГБ RGBA).
    /// Больше — у холстов до 100000×100000: такие пишутся в `.sai2` полосами, а действия, которым
    /// нужна вся картинка сразу (PSD, PNG, раскраска по контуру…), отказываются с сообщением.
    pub fn fits_flat(&self) -> bool {
        u64::from(self.width) * u64::from(self.height) <= MAX_FLAT
    }

    /// Сводит все видимые слои в RGBA по 8 бит на канал (без предумножения).
    pub fn flatten(&self) -> Vec<u8> {
        self.flatten_on(self.background_f32())
    }

    /// Сведение без подложки фона (прозрачное остаётся прозрачным).
    pub fn flatten_clear(&self) -> Vec<u8> {
        self.flatten_on([0.0; 4])
    }

    /// Сводит все видимые слои в RGBA по 16 бит на канал (без предумножения), с подложкой фона.
    pub fn flatten16(&self) -> Vec<u16> {
        self.flatten_into(self.background_f32(), crate::pixel::f32_to_rgba16)
    }

    /// Сведение без подложки фона по 16 бит на канал (без предумножения).
    pub fn flatten_clear16(&self) -> Vec<u16> {
        self.flatten_into([0.0; 4], crate::pixel::f32_to_rgba16)
    }

    fn flatten_on(&self, bg: [f32; 4]) -> Vec<u8> {
        self.flatten_into(bg, |c| to_rgba8(from_f32(c)))
    }

    /// Полоса строк `y0..y1` сведения (RGBA по 8 бит без предумножения): с фоном холста или без.
    /// `y0` — кратно 64. Для больших холстов: сохранение пишет сведённую картинку полосами, а не
    /// одним буфером (у 100000×100000 он был бы 40 ГБ).
    pub fn flatten_rows(&self, y0: u32, y1: u32, with_background: bool) -> Vec<u8> {
        let bg = if with_background { self.background_f32() } else { [0.0; 4] };
        self.flatten_rows_into(bg, |c| to_rgba8(from_f32(c)), y0 as i32, y1.min(self.height) as i32)
    }

    fn flatten_into<T: Copy + Default + Send>(&self, bg: [f32; 4], conv: impl Fn([f32; 4]) -> [T; 4] + Sync) -> Vec<T> {
        self.flatten_rows_into(bg, conv, 0, self.height as i32)
    }

    fn flatten_rows_into<T: Copy + Default + Send>(&self, bg: [f32; 4], conv: impl Fn([f32; 4]) -> [T; 4] + Sync, y0: i32, y1: i32) -> Vec<T> {
        debug_assert!(y0 % TILE == 0);
        let w = self.width as i32;
        let h = (y1 - y0).max(0);
        // размеры — в usize: w·h·4 в i32 переполнялся уже на холсте 23170×23170
        let mut out = vec![T::default(); w as usize * h as usize * 4];
        let rows = (h + TILE - 1) / TILE;
        let cols = (w + TILE - 1) / TILE;
        let row_bytes = w as usize * 4 * TILE as usize;
        let isolate_adjust = self.has_adjust();
        let paper = self.paper_backdrop();
        let render_bg = paper.unwrap_or(if isolate_adjust { [0.0; 4] } else { bg });
        let canvas_fx = self.canvas_paper_fx();
        // полосы по высоте плитки — каждая в своём потоке
        let threads = crate::threads();
        let next = std::sync::atomic::AtomicI32::new(0);
        let strips: Vec<std::sync::Mutex<&mut [T]>> = out.chunks_mut(row_bytes).map(std::sync::Mutex::new).collect();
        std::thread::scope(|scope| {
            for _ in 0..threads.min(rows.max(1) as usize) {
                scope.spawn(|| {
                    let mut buf = vec![render_bg; TILE_LEN];
                    loop {
                        let ty = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if ty >= rows {
                            break;
                        }
                        let mut strip = strips[ty as usize].lock().unwrap();
                        for tx in 0..cols {
                            buf.fill(render_bg);
                            render_group(&self.layers, (tx, y0 / TILE + ty), &mut buf, &self.rcx());
                            if isolate_adjust {
                                composite_background(&mut buf, paper.unwrap_or(bg));
                            }
                            if let Some(fx) = &canvas_fx {
                                fx.apply_f32_tile(&mut buf, tx * TILE, y0 + ty * TILE);
                            }
                            for y in 0..TILE {
                                if ty * TILE + y >= h {
                                    break;
                                }
                                for x in 0..TILE {
                                    let px = tx * TILE + x;
                                    if px >= w {
                                        break;
                                    }
                                    let c = conv(buf[(y * TILE + x) as usize]);
                                    let o = (y as usize * w as usize + px as usize) * 4;
                                    strip[o..o + 4].copy_from_slice(&c);
                                }
                            }
                        }
                    }
                });
            }
        });
        drop(strips);
        out
    }
}

type Buf = Vec<[f32; 4]>;

/// Наибольшая площадь холста, которую сводят одним буфером (см. `fits_flat`): 30000×30000 —
/// наибольший холст в окне программы (3,6 ГБ RGBA).
pub const MAX_FLAT: u64 = 30_000 * 30_000;

/// Выше этой площади заливки с закрытием щелей считаются в рамке рисунка, а не по всему холсту.
pub const DENSE_LIMIT: u64 = 1 << 29;

/// Как сводить: размер холста и цвет эффектов (для каймы и бумаги), кадр таймлайна (у папок
/// анимации — только его cel) и Onion skin (только на экране).
pub struct Rcx {
    pub size: (i32, i32),
    pub fx: u8,
    /// Цвет «бумаги» под прозрачными точками: его видят пространственные коррекции
    /// (色差), чтобы край рисунка не темнел на пустом холсте.
    pub paper: [f32; 4],
    pub frame: Option<u32>,
    pub onion: Option<crate::anim::Onion>,
    /// Снимок параметров коррекций на время прохода показа (см. `display_render_with`).
    pub adjust: Option<std::sync::Arc<HashMap<u64, crate::adjust::Adjust>>>,
    /// Памятка отпечатков `below_hash` на один проход показа: соседние плитки пачки просят
    /// отпечатки одних и тех же плиток по 4–8 раз, и каждая просьба заново хэшировала
    /// 6–8 плиток слоёв (до 1.5 МБ на плитку). Живёт ровно столько, сколько `DisplayRender`.
    pub memo: Option<std::sync::Arc<HashMemo>>,
    /// Фильтр точечной пробы пипеткой: uid слоёв, участвующих в пробе. При `Some` все слои
    /// коррекции и слои вне набора пропускаются, а пространственные быстрые пути (линии,
    /// цветовая аберрация, кэш нижних стопок) отключаются.
    pub sample_allowed: Option<std::sync::Arc<std::collections::HashSet<u64>>>,
    /// Фильтр опорных пикселей заливки: только листья-источники выбора (папки-контейнеры
    /// проходятся, чтобы дойти до них).
    pub source_only: Option<std::sync::Arc<std::collections::HashSet<u64>>>,
}

/// Памятка отпечатков нижней стопки в пределах одного прохода показа. Содержимое холста
/// во время прохода не меняется, поэтому отпечаток по (срез слоёв, плитка) неизменен.
/// 16 корзин: подготовка пачки параллельно читает соседей из разных потоков.
pub struct HashMemo {
    shards: [std::sync::Mutex<HashMap<(usize, usize, Key), Option<u64>>>; 16],
}

impl Default for HashMemo {
    fn default() -> Self {
        Self { shards: std::array::from_fn(|_| std::sync::Mutex::new(HashMap::new())) }
    }
}

impl HashMemo {
    #[inline]
    fn shard(tag: &(usize, usize, Key)) -> usize {
        let mut h = (tag.0 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= (tag.1 as u64).wrapping_mul(0x1656_67b1_9e37_79b9);
        h ^= ((tag.2.0 as u32 as u64) << 32) | (tag.2.1 as u32 as u64);
        ((h ^ (h >> 29)) as usize) & 15
    }

    fn get(&self, tag: (usize, usize, Key)) -> Option<Option<u64>> {
        self.shards[Self::shard(&tag)].lock().unwrap_or_else(|e| e.into_inner()).get(&tag).copied()
    }

    fn put(&self, tag: (usize, usize, Key), v: Option<u64>) {
        self.shards[Self::shard(&tag)].lock().unwrap_or_else(|e| e.into_inner()).insert(tag, v);
    }
}

impl Rcx {
    /// Слой не участвует в точечной пробе пипеткой (коррекции и всё выше выбранного).
    #[inline]
    fn sample_skip(&self, l: &Layer) -> bool {
        match &self.sample_allowed {
            None => false,
            Some(set) => l.adjust.is_some() || !set.contains(&l.uid),
        }
    }

    /// Лист не входит в выбранные опорные слои заливки.
    #[inline]
    fn reference_skip(&self, l: &Layer) -> bool {
        match &self.source_only {
            None => false,
            Some(set) => l.children.is_none() && !set.contains(&l.uid),
        }
    }

    #[inline]
    fn below_hash_memo(&self, layers: &[Layer], key: Key, base: &[[f32; 4]], over: Option<&LiveOver>) -> Option<u64> {
        let Some(m) = &self.memo else {
            return below_hash(layers, key, base, over);
        };
        let tag = (layers.as_ptr() as usize, layers.len(), key);
        if let Some(v) = m.get(tag) {
            return v;
        }
        let v = below_hash(layers, key, base, over);
        m.put(tag, v);
        v
    }
}

/// Предрасчёт показа одной пачки плиток: одинаковые для всех плиток флаги стопки.
pub struct DisplayRender {
    cx: Rcx,
    isolate_adjust: bool,
    paper: Option<[f32; 4]>,
    /// Бумага под коррекцией: показывается, но не участвует в расчёте краски.
    display_paper: Option<[f32; 4]>,
    /// В стопке есть контур: ему нужна копия фона до стопки (иначе её неоткуда взять).
    line_art: bool,
    /// Поле контура на видеокарте (см. [`LineArtFieldGpu`]); `None` — процессор.
    gpu: Option<std::sync::Arc<dyn LineArtFieldGpu>>,
    /// Цвет, которым можно класть пустую плитку, не сводя стопку (`None` — только без коррекции).
    blank: Option<[f32; 4]>,
    /// Отдать сведение без холстовой текстуры «小p» (кэш `full_tiles` в окне; эффект
    /// накладывается отдельно при показе/экспорте, чтобы правка его параметров не сбрасывала
    /// кэш слоёв).
    pub skip_canvas_paper: bool,
}

impl DisplayRender {
    /// Плитка пуста: ни один видимый слой её не задевает. Такие плитки можно класть
    /// фоном без сведения — и считать их одной нитью, не плодя потоки.
    pub fn blank(&self, doc: &Document, key: Key) -> bool {
        doc.live_over.is_none()
            && self.cx.onion.is_none()
            && !doc.layers_paint_touch(key)
            && (!self.isolate_adjust || self.blank.is_some())
    }
}

/// Есть ли в стопке видимый контурный слой — для окна: после штриха пересчитать и соседние
/// плитки (поле берёт 10 пикселей за краем, иначе на стыке остаётся старый контур).
pub fn has_line_art_visible(layers: &[Layer]) -> bool {
    has_line_art(layers)
}

/// Есть ли в стопке пространственная коррекция (контур или аберрация): для неё
/// `render_group_over_base` копирует фон до наложения стопки.
fn has_line_art(layers: &[Layer]) -> bool {
    layers.iter().filter(|l| l.visible).any(|l| {
        (match &l.adjust {
            Some(crate::adjust::Adjust::LineArt(_)) | Some(crate::adjust::Adjust::ChromaticAberration(_)) => l.children.is_none(),
            Some(crate::adjust::Adjust::Details(d)) => l.children.is_none() && !d.is_identity(),
            _ => false,
        }) || l.children.as_deref().is_some_and(has_line_art)
    })
}

thread_local! {
    /// Буфер сведения плитки: 64 КБ на вызов на поток. Без него большие холсты тратят
    /// заметную часть времени на выделение и освобождение памяти под каждую плитку.
    static TILE_BUF: RefCell<Vec<[f32; 4]>> = const { RefCell::new(Vec::new()) };
    /// Подложка под стопкой для слоёв «линий»/«色差»: та же плитка до сведения. Держим
    /// отдельным буфером на поток, чтобы не выделять 64 КБ на каждую плитку.
    static BASE_SCRATCH: RefCell<Vec<[f32; 4]>> = const { RefCell::new(Vec::new()) };
}

thread_local! {
    static PAD_BUF: RefCell<Vec<[f32; 4]>> = const { RefCell::new(Vec::new()) };
}

/// Буфер с запасом под «линии»/«色差»: берётся из запаса потока и возвращается обратно,
/// чтобы не выделять и не освобождать 113–200 КБ на каждую плитку (на Windows выделение
/// таких блоков из кучи под нагрузкой стоит десятки микросекунд).
struct PadBuf(Vec<[f32; 4]>);

impl PadBuf {
    fn zeroed(len: usize) -> Self {
        let mut v = PAD_BUF.with(|c| {
            let mut b = c.borrow_mut();
            if b.capacity() >= len {
                std::mem::take(&mut *b)
            } else {
                Vec::new()
            }
        });
        v.clear();
        v.resize(len, [0.0f32; 4]);
        PadBuf(v)
    }

    /// Буфер под полное заполнение: вызывающий обязан записать все `len` пикселей
    /// (буфер «色差» покрывается центральной плиткой и пересечениями соседей целиком).
    fn blank(len: usize) -> Self {
        let mut v = PAD_BUF.with(|c| {
            let mut b = c.borrow_mut();
            if b.capacity() >= len {
                std::mem::take(&mut *b)
            } else {
                Vec::with_capacity(len)
            }
        });
        v.clear();
        if v.capacity() < len {
            v.reserve_exact(len);
        }
        // SAFETY: все элементы будут записаны копированием до любого чтения.
        unsafe {
            v.set_len(len);
        }
        PadBuf(v)
    }
}


fn chroma_ring_take(_key: Key, _sig: u64) -> Option<PadBuf> {
    // Кольцо меняется на каждом мазке большой кистью (соседи сами под кистью),
    // поэтому хранить многомегабайтные буферы между кадрами смысла нет.
    None
}

fn chroma_ring_put(_key: Key, _sig: u64, _pad: PadBuf) {}

impl Drop for PadBuf {
    fn drop(&mut self) {
        let v = std::mem::take(&mut self.0);
        PAD_BUF.with(|c| {
            if let Ok(mut b) = c.try_borrow_mut() {
                if v.capacity() > b.capacity() {
                    *b = v;
                }
            }
        });
    }
}

/// Есть ли в этом месте холста хоть что-то от слоя (для папки — от любого вложенного).
/// Плитки слоя (у папки — всех вложенных).
fn layer_keys(layer: &Layer) -> Vec<Key> {
    match &layer.children {
        Some(children) => children.iter().flat_map(layer_keys).collect(),
        None => layer.pixels.tiles.keys().copied().collect(),
    }
}

/// Плитки, которые меняются при смене кадра таймлайна: рисунок всех папок анимации (cel
/// и Onion skin). `None` — где-то есть то, что действует на весь холст (слой коррекции в папке
/// анимации), тогда пересчитывать всё.
pub fn anim_tiles(layers: &[Layer]) -> Option<Vec<Key>> {
    fn walk(ls: &[Layer], out: &mut std::collections::HashSet<Key>) -> bool {
        ls.iter().all(|l| match &l.children {
            Some(_) if l.anim.is_some() => all(l, out),
            Some(ch) => walk(ch, out),
            None => true,
        })
    }
    let mut out = std::collections::HashSet::new();
    walk(layers, &mut out).then(|| out.into_iter().collect())
}

/// Плитки рисунка слоя (с папкой — всего, что в ней): что меняется на экране, если слой
/// скрыть или показать. `None` — слой действует на весь холст (слой коррекции).
pub fn layer_tiles(layer: &Layer) -> Option<Vec<Key>> {
    let mut out = std::collections::HashSet::new();
    all(layer, &mut out).then(|| out.into_iter().collect())
}

fn all(l: &Layer, out: &mut std::collections::HashSet<Key>) -> bool {
    if l.adjust.is_some() {
        return false;
    }
    out.extend(l.pixels.tiles.keys().copied());
    if let Some(m) = &l.mask {
        out.extend(m.hide.tiles.keys().copied());
    }
    l.children.iter().flatten().all(|c| all(c, out))
}

fn touches(layer: &Layer, key: Key) -> bool {
    match &layer.children {
        Some(children) => children.iter().any(|c| c.visible && touches(c, key)),
        // слой коррекции действует везде
        None if layer.adjust.is_some() => true,
        None => layer.pixels.tiles.contains_key(&key) || styled_near(layer, key),
    }
}

/// У слоя со стилем рядом с плиткой `key` (в пределах выхода стиля) есть рисунок.
fn styled_near(layer: &Layer, key: Key) -> bool {
    let Some(st) = layer.styles.as_deref() else { return false };
    let n = (st.reach() + TILE - 1) / TILE;
    n > 0 && (-n..=n).any(|dy| (-n..=n).any(|dx| layer.pixels.tiles.contains_key(&(key.0 + dx, key.1 + dy))))
}

/// Наибольший пиксельный запас выборки, который видимые слои/эффекты/коррекции
/// документа распространяют за границу изменённой плитки (0 — пространственных
/// зависимостей нет).
pub fn spatial_reach_px(layers: &[Layer], canvas: (u32, u32)) -> i32 {
    let canvas_i = (canvas.0.max(1) as i32, canvas.1.max(1) as i32);
    layers
        .iter()
        .map(|l| {
            if !l.visible {
                return 0;
            }
            let styles = l.styles.as_deref().map_or(0, |s| s.reach());
            let spatial = match &l.adjust {
                Some(crate::adjust::Adjust::ChromaticAberration(ca)) => ca.reach(),
                Some(crate::adjust::Adjust::Details(d)) => d.reach(canvas_i),
                Some(crate::adjust::Adjust::LineArt(_)) => GPU_LINEART_MARGIN,
                _ => 0,
            };
            let own = styles.max(spatial).max(crate::effects::fringe_reach(l));
            let children = l.children.as_deref().map_or(0, |c| spatial_reach_px(c, canvas));
            own.max(children).max(0)
        })
        .max()
        .unwrap_or(0)
}

/// Насколько плиток вокруг выходят стили слоёв и пространственные коррекции документа
/// (0 — ни стилей, ни «Хроматической аберрации»).
pub fn style_ring(layers: &[Layer], canvas: (u32, u32)) -> i32 {
    let reach = spatial_reach_px(layers, canvas);
    if reach <= 0 {
        0
    } else {
        (reach + TILE - 1) / TILE
    }
}

/// Таблица «яркость + контраст» (depth = 0) на 15-битные значения непрозрачного пикселя.
/// Строится один раз на параметры и переиспользуется всеми потоками и плитками, поэтому
/// перетаскивание ползунка не платит за 32769 вычислений на каждую плитку.
pub fn brightness_lut(brightness: i32, contrast: i32) -> Arc<Vec<u16>> {
    static CACHE: OnceLock<Mutex<(i32, i32, Option<Arc<Vec<u16>>>)>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new((0, 0, None)));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.0 == brightness && guard.1 == contrast {
        if let Some(l) = &guard.2 {
            return Arc::clone(l);
        }
    }
    let b = brightness as f64 * 0.01;
    let bb = b * b;
    let k = contrast as f64 * 0.01;
    let kk = if k >= 0.0 { k * k * 4.0 + 1.0 } else { k + 1.0 };
    let a = ONE as f64;
    let mut lut = vec![0u16; ONE as usize + 1];
    for (q, slot) in lut.iter_mut().enumerate() {
        let c = q as f64 / a;
        let v = if b >= 0.0 { (c + c * bb + bb).min(1.0) } else { (c - (1.0 - c) * bb - bb).max(0.0) };
        let v = (v - 0.5) * kk + 0.5;
        *slot = (v.clamp(0.0, 1.0) * a + 0.5) as u16;
    }
    let lut = Arc::new(lut);
    *guard = (brightness, contrast, Some(Arc::clone(&lut)));
    lut
}

/// Предвычисленные коэффициенты «яркость + контраст» (depth = 0) для полупрозрачных
/// пикселей: обе операции — линейные по цвету (яркость: A·c + B, контраст: ·kk + C),
/// поэтому деление на альфу не нужно — считаем в домноженных на альфу координатах.
struct BcFast {
    lut: Arc<Vec<u16>>,
    a: f64,
    b: f64,
    kk: f64,
    c: f64,
    positive: bool,
}

impl BcFast {
    fn new(brightness: i32, contrast: i32) -> Self {
        let b = brightness as f64 * 0.01;
        let bb = b * b;
        let k = contrast as f64 * 0.01;
        let kk = if k >= 0.0 { k * k * 4.0 + 1.0 } else { k + 1.0 };
        Self {
            lut: brightness_lut(brightness, contrast),
            a: 1.0 + bb,
            b: if b >= 0.0 { bb } else { -2.0 * bb },
            kk,
            c: 0.5 * (1.0 - kk),
            positive: b >= 0.0,
        }
    }
}

/// Слой коррекции на точки `buf` (`key` — для маски): цвет — по коррекции, режимом и
/// непрозрачностью слоя, альфа прежняя.
fn adjust_into(layer: &Layer, a: &crate::adjust::Adjust, key: Key, buf: &mut [[f32; 4]]) {
    let mask = layer.mask.as_ref().and_then(|m| m.hide.tiles.get(&key));
    let x0 = key.0 * TILE;
    let y0 = key.1 * TILE;
    // Самый частый случай — слой коррекции без маски, режим «Обычный», непрозрачность 100%:
    // точечные коррекции считаются быстрым путём (тот же 15-битный результат, без общего
    // пути с делением на альфу и наложением на каждую точку).
    if layer.mask.is_none()
        && layer.mode == crate::blend::BlendMode::Normal
        && layer.opacity == 1.0
        && !matches!(a, crate::adjust::Adjust::BrightnessContrast(_))
        && crate::adjust_fast::pointwise(a, buf, x0, y0)
    {
        return;
    }
    // Быстрый путь для самого частого случая: непрозрачный слой «Яркость/Контраст» без
    // маски, depth = 0, режим «Обычный», непрозрачность 100%. Канал не зависит от других,
    // поэтому непрозрачный пиксель — просто таблица 15-битного значения.
    let fast_bc = match (layer.mask.as_ref(), layer.mode, layer.opacity, a) {
        (None, crate::blend::BlendMode::Normal, op, crate::adjust::Adjust::BrightnessContrast(bc)) if op == 1.0 && bc.depth == 0 => {
            Some((BcFast::new(bc.brightness, bc.contrast), bc.contrast == 0))
        }
        _ => None,
    };
    let quant = |v: f32| -> u16 { (v.clamp(0.0, 1.0) * ONE as f32 + 0.5) as u16 };
    let inv_one = 1.0 / ONE as f32;
    for (i, b) in buf.iter_mut().enumerate() {
        if b[3] <= 0.0 {
            continue;
        }
        if let Some((fast, plain)) = &fast_bc {
            if b[3] == 1.0 {
                let q = |v: f32| -> u16 { quant(v) };
                *b = [
                    fast.lut[q(b[0]) as usize] as f32 * inv_one,
                    fast.lut[q(b[1]) as usize] as f32 * inv_one,
                    fast.lut[q(b[2]) as usize] as f32 * inv_one,
                    1.0,
                ];
                continue;
            }
            // Полупрозрачный пиксель: тот же результат в 15-битных величинах, без делений.
            // У самой границы округления (доли ~1e-5) — эталонный скалярный путь, чтобы
            // совпадение с прежним выводом было побитовым, а не «почти».
            let al = b[3];
            let qa = quant(al);
            let qaf = qa as f64;
            let mut out = [0u16; 3];
            let mut ok = true;
            if qa > 0 {
                for c in 0..3 {
                    let qi = quant(b[c]).min(qa) as f64;
                    let mut t = fast.a * qi + fast.b * qaf;
                    t = if fast.positive { t.min(qaf) } else { t.max(0.0) };
                    let u = if *plain { t.clamp(0.0, qaf) } else { (t * fast.kk + qaf * fast.c).clamp(0.0, qaf) };
                    let x = u + 0.5;
                    // x лежит в [0.5, 32768.5]; floor — усечением, без round()/floor().
                    let fl = x as u32;
                    let frac = x - fl as f64;
                    if !(1e-5..=0.99999).contains(&frac) {
                        ok = false;
                        break;
                    }
                    out[c] = fl as u16;
                }
            }
            if ok {
                let fix = |q: u16| (q as f32 * inv_one / al) * al;
                *b = [fix(out[0]), fix(out[1]), fix(out[2]), al];
                continue;
            }
        }
        let k = mask.map_or(1.0, |t| 1.0 - t.0[i].min(0x4000) as f32 / 16384.0) * layer.opacity;
        if k <= 0.0 {
            continue;
        }
        let al = b[3];
        let x = x0 + i as i32 % TILE;
        let y = y0 + i as i32 / TILE;
        let adj = crate::pixel::to_f32(a.apply_at(crate::pixel::from_f32(*b), x, y));
        let opaque = [b[0] / al, b[1] / al, b[2] / al, 1.0];
        let top = [adj[0] / al, adj[1] / al, adj[2] / al, 1.0];
        let mixed = composite(layer.mode, opaque, top, k);
        *b = [mixed[0] * al, mixed[1] * al, mixed[2] * al, al];
    }
}

/// «线条强化»: поле края считается по рисунку под слоем с запасом в 10 px, поэтому
/// линии не рвутся на стыках плиток. Соседние плитки рисуются тем же стеком ниже
/// слоя; для обычной папки базой служит её фон, для сквозной — то, что уже под папкой.
#[allow(clippy::too_many_arguments)]
const LA_PAD: usize = 10;
const LA_PW: usize = TILE as usize + LA_PAD * 2;

/// Буфер с запасом 10 px вокруг плитки: центр — `buf`, вокруг — нижние стопки восьми
/// соседей (из кеша `LINE_ART_BELOW` или считаются и кладутся туда). Возвращает буфер
/// и его отпечаток (`hpadded`).
#[allow(clippy::too_many_arguments)]
/// Свести нижнюю стопку `layers[..index]` для соседней плитки. Если известен слой,
/// который меняет текущий штрих (`split`), нижняя часть под ним берётся из кэша по
/// отпечатку — от мазка к мазку она не меняется.
#[allow(clippy::too_many_arguments)]
fn compute_below_with_split(
    layers: &[Layer],
    index: usize,
    split: Option<usize>,
    key: Key,
    base: &[[f32; 4]],
    cx: &Rcx,
    over: Option<&LiveOver>,
    gpu: Option<&dyn LineArtFieldGpu>,
) -> std::sync::Arc<Vec<[f32; 4]>> {
    if let Some(k) = split {
        if k > 0 && k < index {
            if let Some(ph) = cx.below_hash_memo(&layers[..k], key, base, over) {
                let pref = match below_get(key, ph) {
                    Some(v) => v,
                    None => {
                        let compute = || -> std::sync::Arc<Vec<[f32; 4]>> {
                            let mut fresh = base.to_vec();
                            render_group_over_base(&layers[..k], key, &mut fresh, cx, over, None, gpu);
                            std::sync::Arc::new(fresh)
                        };
                        below_neighbor(key, ph, compute)
                    }
                };
                let mut fresh = pref.to_vec();
                render_group_over_base(&layers[k..index], key, &mut fresh, cx, over, None, gpu);
                return std::sync::Arc::new(fresh);
            }
        }
    }
    let mut fresh = base.to_vec();
    render_group_over_base(&layers[..index], key, &mut fresh, cx, over, Some(base), gpu);
    std::sync::Arc::new(fresh)
}

fn line_art_padded(
    layers: &[Layer],
    index: usize,
    split: Option<usize>,
    key: Key,
    buf: &[[f32; 4]],
    base: &[[f32; 4]],
    cx: &Rcx,
    over: Option<&LiveOver>,
    gpu: Option<&dyn LineArtFieldGpu>,
    pt: bool,
) -> (PadBuf, u64) {
    let t0 = std::time::Instant::now();
    let mut padbuf = PadBuf::zeroed(LA_PW * LA_PW);
    let padded: &mut [[f32; 4]] = &mut padbuf.0;
    // центральная плитка уже сведена в `buf`
    for y in 0..TILE as usize {
        padded[(y + LA_PAD) * LA_PW + LA_PAD..(y + LA_PAD) * LA_PW + LA_PAD + TILE as usize].copy_from_slice(&buf[y * TILE as usize..(y + 1) * TILE as usize]);
    }
    let t_nb = std::time::Instant::now();
    for dy in -1..=1 {
        for dx in -1..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let nk = (key.0 + dx, key.1 + dy);
            // нижняя часть стопки по соседу не меняется от кадра к кадру — держим её по
            // отпечатку содержимого; при штрихе считается заново только плитка под краской
            let t_h = std::time::Instant::now();
            let hash = cx.below_hash_memo(&layers[..index], nk, base, over);
            if pt {
                prof::add(5, t_h);
            }
            let t_g = std::time::Instant::now();
            let cached = hash.and_then(|h| below_get(nk, h));
            if pt {
                prof::add(18, t_g);
            }
            let nb = match cached {
                Some(v) => v,
                None => {
                    let t_m = std::time::Instant::now();
                    let compute = || -> std::sync::Arc<Vec<[f32; 4]>> {
                        compute_below_with_split(layers, index, split, nk, base, cx, over, gpu)
                    };
                    let arc = match hash {
                        Some(h) => below_neighbor(nk, h, compute),
                        None => compute(),
                    };
                    if pt {
                        prof::add(19, t_m);
                        prof::V[21].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    arc
                }
            };
            let ox = (dx * TILE as i32) as isize;
            let oy = (dy * TILE as i32) as isize;
            // только пересечение соседней плитки с `padded`, построчно без проверок на точку
            let x0 = (LA_PAD as isize + ox).max(0) as usize;
            let x1 = ((LA_PAD as isize + ox + TILE as isize).min(LA_PW as isize)).max(0) as usize;
            let y0 = (LA_PAD as isize + oy).max(0) as usize;
            let y1 = ((LA_PAD as isize + oy + TILE as isize).min(LA_PW as isize)).max(0) as usize;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let len = x1 - x0;
            let sx0 = (x0 as isize - LA_PAD as isize - ox) as usize;
            let t_c = std::time::Instant::now();
            for py in y0..y1 {
                let sy = (py as isize - LA_PAD as isize - oy) as usize;
                padded[py * LA_PW + x0..py * LA_PW + x0 + len].copy_from_slice(&nb[sy * TILE as usize + sx0..sy * TILE as usize + sx0 + len]);
            }
            if pt {
                prof::add(20, t_c);
            }
        }
    }
    if pt {
        prof::add(4, t_nb);
        prof::add(6, t0);
    }
    let t_ph = std::time::Instant::now();
    let ph = hpadded(padded);
    if pt {
        prof::add(23, t_ph);
    }
    (padbuf, ph)
}

/// Наложить готовое поле «линий» на плитку (с учётом маски/режима/непрозрачности слоя).
fn apply_line_art_layer(layer: &Layer, la: &crate::adjust::LineArt, key: Key, buf: &mut [[f32; 4]], field: &[f32], pt: bool) {
    let t_a = std::time::Instant::now();
    if layer.mask.is_none() && layer.mode == crate::blend::BlendMode::Normal && layer.opacity == 1.0 {
        crate::adjust_fx::line_art_apply(buf, field, la);
        if pt {
            prof::add(8, t_a);
        }
        return;
    }
    let mask = layer.mask.as_ref().and_then(|m| m.hide.tiles.get(&key));
    let mut adjusted = buf.to_vec();
    crate::adjust_fx::line_art_apply(&mut adjusted, field, la);
    for (i, b) in buf.iter_mut().enumerate() {
        if b[3] <= 0.0 {
            continue;
        }
        let k = mask.map_or(1.0, |t| 1.0 - t.0[i].min(0x4000) as f32 / 16384.0) * layer.opacity;
        if k <= 0.0 {
            continue;
        }
        let al = b[3];
        let adj = adjusted[i];
        let opaque = [b[0] / al, b[1] / al, b[2] / al, 1.0];
        let top = [adj[0] / al, adj[1] / al, adj[2] / al, 1.0];
        let mixed = composite(layer.mode, opaque, top, k);
        *b = [mixed[0] * al, mixed[1] * al, mixed[2] * al, al];
    }
}

fn line_art_into(
    layer: &Layer,
    la: &crate::adjust::LineArt,
    layers: &[Layer],
    index: usize,
    key: Key,
    buf: &mut [[f32; 4]],
    cx: &Rcx,
    over: Option<&LiveOver>,
    base: &[[f32; 4]],
    gpu: Option<&dyn LineArtFieldGpu>,
) {
    let pt = prof::on();
    let (mut padbuf, ph) = line_art_padded(layers, index, None, key, buf, base, cx, over, gpu, pt);
    let padded: &mut [[f32; 4]] = &mut padbuf.0;
    let t_f = std::time::Instant::now();
    let field = match field_get(layer.uid, la.thickness, key, ph) {
        Some(f) => f,
        None => {
            let f = gpu
                .and_then(|g| g.field(padded, LA_PW, LA_PW, LA_PAD, LA_PAD, TILE as usize, TILE as usize, la.thickness))
                .filter(|f| f.len() == TILE_LEN)
                .unwrap_or_else(|| crate::adjust_fx::line_art_field(padded, LA_PW, LA_PW, LA_PAD, LA_PAD, TILE as usize, TILE as usize, la.thickness));
            let f = std::sync::Arc::new(f);
            field_put(layer.uid, la.thickness, key, ph, f.clone());
            if pt {
                prof::V[22].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            f
        }
    };
    if pt {
        prof::add(7, t_f);
    }
    apply_line_art_layer(layer, la, key, buf, &field, pt);
}

/// C3 «Хроматическая аберрация»: как «линии», читает соседей, но запас шире — по параметрам
/// слоя (до нескольких плиток). Нижняя стопка в соседях считается тем же стеком и кэшируется.
#[allow(clippy::too_many_arguments)]
/// Собрать буфер «色差» с запасом вокруг плитки: сама плитка и кэшированные нижние
/// стопки соседей (считаются через `below_neighbor`, если ещё не готовы).
/// Собрать буфер с запасом `pad` вокруг плитки: сама плитка и кэшированные нижние
/// стопки соседей (считаются через `below_neighbor`, если ещё не готовы).
#[allow(clippy::too_many_arguments)]
fn spatial_padded(
    layers: &[Layer],
    index: usize,
    split: Option<usize>,
    key: Key,
    buf: &[[f32; 4]],
    base: &[[f32; 4]],
    pad_px: i32,
    cx: &Rcx,
    over: Option<&LiveOver>,
    gpu: Option<&dyn LineArtFieldGpu>,
    pt: bool,
) -> (PadBuf, usize, usize) {
    let pad = pad_px.max(1) as usize;
    let pw = TILE as usize + pad * 2;
    let ph = pw;
    let n = pad.div_ceil(TILE as usize) as i32;
    let t0 = std::time::Instant::now();
    let mut padbuf = PadBuf::blank(pw * pw);
    let padded: &mut [[f32; 4]] = &mut padbuf.0;
    for y in 0..TILE as usize {
        padded[(y + pad) * pw + pad..(y + pad) * pw + pad + TILE as usize]
            .copy_from_slice(&buf[y * TILE as usize..(y + 1) * TILE as usize]);
    }
    let t_nb = std::time::Instant::now();
    for dy in -n..=n {
        for dx in -n..=n {
            if dx == 0 && dy == 0 {
                continue;
            }
            let nk = (key.0 + dx, key.1 + dy);
            let t_h = std::time::Instant::now();
            let hash = cx.below_hash_memo(&layers[..index], nk, base, over);
            if pt {
                prof::add(12, t_h);
            }
            let nb = match hash.and_then(|h| below_get(nk, h)) {
                Some(v) => v,
                None => {
                    let compute = || -> std::sync::Arc<Vec<[f32; 4]>> {
                        compute_below_with_split(layers, index, split, nk, base, cx, over, gpu)
                    };
                    match hash {
                        Some(h) => below_neighbor(nk, h, compute),
                        None => compute(),
                    }
                }
            };
            let ox = (dx * TILE as i32) as isize;
            let oy = (dy * TILE as i32) as isize;
            let x0 = (pad as isize + ox).max(0) as usize;
            let x1 = ((pad as isize + ox + TILE as isize).min(pw as isize)).max(0) as usize;
            let y0 = (pad as isize + oy).max(0) as usize;
            let y1 = ((pad as isize + oy + TILE as isize).min(ph as isize)).max(0) as usize;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let len = x1 - x0;
            let sx0 = (x0 as isize - pad as isize - ox) as usize;
            for py in y0..y1 {
                let sy = (py as isize - pad as isize - oy) as usize;
                padded[py * pw + x0..py * pw + x0 + len]
                    .copy_from_slice(&nb[sy * TILE as usize + sx0..sy * TILE as usize + sx0 + len]);
            }
        }
    }
    if pt {
        prof::add(11, t_nb);
        prof::add(13, t0);
    }
    (padbuf, pad, pw)
}

#[allow(clippy::too_many_arguments)]
fn chroma_padded(
    layers: &[Layer],
    index: usize,
    split: Option<usize>,
    key: Key,
    buf: &[[f32; 4]],
    base: &[[f32; 4]],
    ca: &crate::adjust::ChromaticAberration,
    cx: &Rcx,
    over: Option<&LiveOver>,
    gpu: Option<&dyn LineArtFieldGpu>,
    pt: bool,
) -> (PadBuf, usize, usize, Option<u64>) {
    let (b, p, w) = spatial_padded(layers, index, split, key, buf, base, ca.reach(), cx, over, gpu, pt);
    (b, p, w, None)
}

/// Буферы с запасом для «Детали»: ширина запаса зависит только от размера холста.
#[allow(clippy::too_many_arguments)]
fn details_padded(
    layers: &[Layer],
    index: usize,
    split: Option<usize>,
    key: Key,
    buf: &[[f32; 4]],
    base: &[[f32; 4]],
    details: &crate::adjust::Details,
    cx: &Rcx,
    over: Option<&LiveOver>,
    gpu: Option<&dyn LineArtFieldGpu>,
    pt: bool,
) -> (PadBuf, usize, usize) {
    spatial_padded(layers, index, split, key, buf, base, details.reach(cx.size), cx, over, gpu, pt)
}

fn chroma_key_of(uid: u64, ca: &crate::adjust::ChromaticAberration, key: Key, cx: &Rcx, ph: u64) -> ChromaKey {
    (
        uid,
        [ca.strength.to_bits(), ca.edge_sharpen.to_bits(), ca.angle.to_bits(), ca.corner_boost.to_bits(), ca.dynamic_blur.to_bits()],
        key,
        cx.size,
        [cx.paper[0].to_bits(), cx.paper[1].to_bits(), cx.paper[2].to_bits()],
        ph,
    )
}

/// Наложить готовый результат «色差» на плитку с учётом маски/режима/непрозрачности слоя.
fn apply_chroma_layer(layer: &Layer, key: Key, buf: &mut [[f32; 4]], adjusted: &[[f32; 4]], pt: bool) {
    let t_a = std::time::Instant::now();
    if layer.mask.is_none() && layer.mode == crate::blend::BlendMode::Normal && layer.opacity == 1.0 {
        buf.copy_from_slice(adjusted);
        if pt {
            prof::add(15, t_a);
        }
        return;
    }
    let mask = layer.mask.as_ref().and_then(|m| m.hide.tiles.get(&key));
    for (i, b) in buf.iter_mut().enumerate() {
        if b[3] <= 0.0 {
            continue;
        }
        let k = mask.map_or(1.0, |t| 1.0 - t.0[i].min(0x4000) as f32 / 16384.0) * layer.opacity;
        if k <= 0.0 {
            continue;
        }
        let al = b[3];
        let adj = adjusted[i];
        let opaque = [b[0] / al, b[1] / al, b[2] / al, 1.0];
        let top = [adj[0] / al, adj[1] / al, adj[2] / al, 1.0];
        let mixed = composite(layer.mode, opaque, top, k);
        *b = [mixed[0] * al, mixed[1] * al, mixed[2] * al, al];
    }
    if pt {
        prof::add(15, t_a);
    }
}

fn chromatic_into(
    layer: &Layer,
    ca: &crate::adjust::ChromaticAberration,
    layers: &[Layer],
    index: usize,
    key: Key,
    buf: &mut [[f32; 4]],
    cx: &Rcx,
    over: Option<&LiveOver>,
    base: &[[f32; 4]],
    gpu: Option<&dyn LineArtFieldGpu>,
) {
    let pt = prof::on();
    let (padbuf, pad, pw, ring_sig) = chroma_padded(layers, index, None, key, buf, base, ca, cx, over, gpu, pt);
    let padded: &[[f32; 4]] = &padbuf.0;
    // Готовый результат по отпечатку заполнения с запасом: соседние плитки «линий» и
    // повторные показы той же плитки не гоняют синхронный проход по видеокарте заново.
    let t_ph = std::time::Instant::now();
    let ph = hpadded(padded);
    if pt {
        prof::add(13, t_ph);
    }
    let ckey = chroma_key_of(layer.uid, ca, key, cx, ph);
    let t_f = std::time::Instant::now();
    let adjusted: std::sync::Arc<Vec<[f32; 4]>> = match chroma_get(&ckey) {
        Some(v) => v,
        None => {
            let v = gpu
                .and_then(|g| {
                    g.chromatic(
                        padded,
                        pw,
                        pw,
                        pad,
                        key,
                        cx.size,
                        [cx.paper[0], cx.paper[1], cx.paper[2]],
                        ca,
                    )
                })
                .filter(|v| v.len() == TILE_LEN)
                .unwrap_or_else(|| {
                    let mut a = buf.to_vec();
                    crate::adjust_fx::chromatic_apply(&mut a, padded, pw, pad, key, cx.size, [cx.paper[0], cx.paper[1], cx.paper[2]], ca);
                    a
                });
            let v = std::sync::Arc::new(v);
            chroma_put(ckey, v.clone());
            v
        }
    };
    if pt {
        prof::add(14, t_f);
    }
    apply_chroma_layer(layer, key, buf, &adjusted, pt);
    if let Some(sig) = ring_sig {
        chroma_ring_put(key, sig, padbuf);
    }
}

fn details_key_of(uid: u64, d: &crate::adjust::Details, key: Key, cx: &Rcx, ph: u64) -> DetailsKey {
    (
        uid,
        [
            d.sharpness.to_bits(),
            d.clarity.to_bits(),
            d.dehaze.to_bits(),
            d.structure.to_bits(),
            d.center.to_bits(),
            d.emboss.to_bits(),
        ],
        key,
        cx.size,
        [cx.paper[0].to_bits(), cx.paper[1].to_bits(), cx.paper[2].to_bits()],
        ph,
    )
}

fn details_into(
    layer: &Layer,
    d: &crate::adjust::Details,
    layers: &[Layer],
    index: usize,
    key: Key,
    buf: &mut [[f32; 4]],
    cx: &Rcx,
    over: Option<&LiveOver>,
    base: &[[f32; 4]],
    gpu: Option<&dyn LineArtFieldGpu>,
) {
    if d.is_identity() {
        return;
    }
    let pt = prof::on();
    let paper = [cx.paper[0], cx.paper[1], cx.paper[2]];
    let pad_px = d.reach(cx.size);
    let sig = details_content_sig(layers, index, key, base, cx, over, pad_px);
    let mut content_token = sig;
    if let Some(tok) = sig {
        let ckey = details_key_of(layer.uid, d, key, cx, tok);
        if let Some(v) = details_get(&ckey) {
            apply_chroma_layer(layer, key, buf, &v, pt);
            return;
        }
    }
    let mut field = content_token.and_then(|tok| details_field_get(layer.uid, key, cx.size, paper, tok));
    if field.is_none() {
        let (padbuf, pad, pw) = details_padded(layers, index, None, key, buf, base, d, cx, over, gpu, pt);
        let padded: &[[f32; 4]] = &padbuf.0;
        let tok = match content_token {
            Some(t) => t,
            None => {
                let h = hpadded(padded);
                content_token = Some(h);
                h
            }
        };
        let ckey = details_key_of(layer.uid, d, key, cx, tok);
        if let Some(v) = details_get(&ckey) {
            apply_chroma_layer(layer, key, buf, &v, pt);
            return;
        }
        field = details_field_get(layer.uid, key, cx.size, paper, tok);
        if field.is_none() {
            let luma = crate::adjust_fx::details_build_luma(padded, pw, pad, key, cx.size, paper);
            let v = gpu
                .and_then(|g| g.details_field(&luma, pw, pw, pad, key, cx.size))
                .filter(|v| v.len() == TILE_LEN)
                .unwrap_or_else(|| crate::adjust_fx::details_field_from_luma(&luma, pw, pad, cx.size));
            let arc = std::sync::Arc::new(v);
            details_field_put(layer.uid, key, cx.size, paper, tok, arc.clone());
            field = Some(arc);
        }
    }
    let tok = content_token.unwrap_or(0);
    let ckey = details_key_of(layer.uid, d, key, cx, tok);
    let t_f = std::time::Instant::now();
    let adjusted: std::sync::Arc<Vec<[f32; 4]>> = match details_get(&ckey) {
        Some(v) => v,
        None => {
            let field = field.expect("поле Деталей");
            let mut a = buf.to_vec();
            crate::adjust_fx::details_combine_tile(&mut a, buf, &field, key, cx.size, d);
            let v = std::sync::Arc::new(a);
            details_put(ckey, v.clone());
            v
        }
    };
    if pt {
        prof::add(14, t_f);
    }
    apply_chroma_layer(layer, key, buf, &adjusted, pt);
}

/// Содержимое слоя или папки в одной плитке, без учёта его режима и непрозрачности.
fn layer_source(layer: &Layer, key: Key, cx: &Rcx, over: Option<&LiveOver>) -> Option<Buf> {
    let mut buf = layer_content(layer, key, cx, over)?;
    if let Some(tile) = layer.mask.as_ref().and_then(|m| m.hide.tiles.get(&key)) {
        for (px, &m) in buf.iter_mut().zip(tile.0.iter()) {
            let k = 1.0 - m.min(0x4000) as f32 / 16384.0;
            *px = px.map(|v| v * k);
        }
    }
    Some(buf)
}

/// Содержимое слоя или папки без маски. `over` — плитки-заместители незавершённого штриха:
/// влажный край показывает их, а не сырые пиксели слоя.
fn layer_content(layer: &Layer, key: Key, cx: &Rcx, over: Option<&LiveOver>) -> Option<Buf> {
    match &layer.children {
        Some(children) if layer.anim.is_some() && cx.frame.is_some() => anim_content(layer, children, key, cx, over),
        Some(children) => {
            if !children.iter().any(|c| c.visible && touches(c, key)) {
                return None;
            }
            let mut buf = vec![[0.0f32; 4]; TILE_LEN];
            render_group_over(children, key, &mut buf, cx, over);
            Some(buf)
        }
        None => {
            let tile = over
                .filter(|o| o.uid == layer.uid)
                .and_then(|o| o.tiles.get(&key))
                .or_else(|| layer.pixels.tiles.get(&key))?;
            Some(tile.0.iter().map(|p| to_f32(*p)).collect())
        }
    }
}

/// Папка анимации при включённом таймлайне: cel текущего кадра, на экране — с Onion skin
/// (соседние cel окрашены и полупрозрачны, под текущим).
fn anim_content(layer: &Layer, children: &[Layer], key: Key, cx: &Rcx, over: Option<&LiveOver>) -> Option<Buf> {
    let track = layer.anim.as_deref()?;
    let f = cx.frame?;
    let one = |name: &str| -> Option<Buf> {
        let i = children.iter().position(|c| c.name == name)?;
        let c = &children[i];
        if !c.visible || !touches(c, key) {
            return None;
        }
        let mut buf = vec![[0.0f32; 4]; TILE_LEN];
        render_group_over(&children[i..=i], key, &mut buf, cx, over);
        Some(buf)
    };
    let mut out: Option<Buf> = None;
    if let Some(o) = cx.onion {
        let (before, after) = track.neighbours(f, o.before as usize, o.after as usize);
        // дальние снизу: сначала самые далёкие
        let mut skins: Vec<(&str, usize, [u8; 3])> = before.iter().enumerate().map(|(k, n)| (*n, k, o.color_before)).collect();
        skins.extend(after.iter().enumerate().map(|(k, n)| (*n, k, o.color_after)));
        skins.sort_by_key(|s| std::cmp::Reverse(s.1));
        for (name, k, color) in skins {
            let Some(src) = one(name) else { continue };
            let a = (o.opacity - o.step * k as f32).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            let c = color.map(|v| v as f32 / 255.0);
            let dst = out.get_or_insert_with(|| vec![[0.0f32; 4]; TILE_LEN]);
            for (d, s) in dst.iter_mut().zip(&src) {
                let sa = s[3] * a;
                if sa <= 0.0 {
                    continue;
                }
                let col = if o.tint { [c[0] * sa, c[1] * sa, c[2] * sa] } else { [s[0] * a, s[1] * a, s[2] * a] };
                for ch in 0..3 {
                    d[ch] = col[ch] + d[ch] * (1.0 - sa);
                }
                d[3] = sa + d[3] * (1.0 - sa);
            }
        }
    }
    if let Some(cur) = track.cel_at(f).and_then(one) {
        match out.as_mut() {
            Some(dst) => {
                for (d, s) in dst.iter_mut().zip(&cur) {
                    for ch in 0..4 {
                        d[ch] = s[ch] + d[ch] * (1.0 - s[3]);
                    }
                }
            }
            None => out = Some(cur),
        }
    }
    out
}

/// Бумага слоя на его плитку.
fn apply_paper(layer: &Layer, key: Key, buf: &mut [[f32; 4]], cx: &Rcx) {
    let Some(paper) = &layer.paper else { return };
    if !paper.enabled {
        return;
    }
    let Some(tex) = &paper.texture else { return };
    let (x0, y0) = (key.0 * TILE, key.1 * TILE);
    let (w, h) = (TILE as usize, TILE as usize);
    // Центр холста в координатах текселей (точка `x` попадает в тексель `x`): середина
    // между крайними пикселями `0..size-1`, а не `size * 0.5` — иначе поворот на 180°
    // сдвигал бы рисунок на пиксель.
    let center = ((cx.size.0 as f32 - 1.0) * 0.5, (cx.size.1 as f32 - 1.0) * 0.5);
    match paper.color_mode {
        crate::paper::PaperColorMode::Sai => {
            // Прежний алгоритм SAI по альфе не меняется: при повороте 0 — та же `sample`
            // бит в бит, поворот только меняет координаты выборки.
            if paper.strength == 0 {
                return;
            }
            let vals = if paper.rotation.abs() < 0.0005 {
                crate::paper::sample(tex, paper.scale, x0, y0, w, h)
            } else {
                crate::paper::sample_rot_center(tex, paper.scale, paper.rotation, center, x0, y0, w, h)
            };
            crate::paper::apply(buf, &vals, paper.strength, cx.fx);
        }
        crate::paper::PaperColorMode::XiaoP => {
            // «小p» теперь холстовая текстура (`Document::canvas_paper`): накладывается один
            // раз на итоговое сведение, а не на каждый слой. Старые файлы с `layer.paper`
            // в этом режиме переводятся в `canvas_paper` при загрузке.
        }
    }
}

/// Накладывает стопку слоёв (снизу вверх) на `backdrop` в пределах одной плитки.
/// `size` — размер холста (кайма за краем холста продолжает крайние точки, как в SAI).
/// Маска как картинка (значение — во всех каналах), чтобы сдвигать и трансформировать её теми
/// же функциями, что и пиксели слоя. 0x4000 у маски — это ONE у пикселя.
fn mask_as_color(m: &MaskMap) -> ColorMap {
    let mut out = ColorMap::new();
    for (k, t) in &m.tiles {
        let tile = out.tile_mut(*k);
        for (p, &v) in tile.0.iter_mut().zip(t.0.iter()) {
            let a = (v.min(0x4000) as u32 * 2).min(ONE) as u16;
            *p = [a, a, a, a];
        }
    }
    out.tiles.retain(|_, t| t.0.iter().any(|p| p[3] != 0));
    out
}

fn color_as_mask(c: &ColorMap) -> MaskMap {
    let mut out = MaskMap::new();
    for (k, t) in &c.tiles {
        let tile = out.tile_mut(*k);
        for (v, p) in tile.0.iter_mut().zip(t.0.iter()) {
            *v = (p[3] as u32).div_ceil(2).min(0x4000) as u16;
        }
    }
    out.tiles.retain(|_, t| t.0.iter().any(|&v| v != 0));
    out
}

/// Сведение группы слоёв в буфер плитки; `over` — плитки-заместители незавершённого штриха
/// с «влажным краем» (для показа, не для сохранения).
/// Накладывает однотонный фон под уже сведённые слои (фон не должен проходить через
/// корректирующие слои, поэтому его кладут после них).
fn composite_background(buf: &mut [[f32; 4]], bg: [f32; 4]) {
    if bg[3] <= 0.0 {
        return;
    }
    for p in buf.iter_mut() {
        let a = p[3];
        *p = [p[0] + bg[0] * (1.0 - a), p[1] + bg[1] * (1.0 - a), p[2] + bg[2] * (1.0 - a), a + bg[3] * (1.0 - a)];
    }
}

fn render_group_over(layers: &[Layer], key: Key, backdrop: &mut [[f32; 4]], cx: &Rcx, over: Option<&LiveOver>) {
    let base = (cx.sample_allowed.is_none() && cx.source_only.is_none() && has_line_art(layers)).then(|| backdrop.to_vec());
    render_group_over_base(layers, key, backdrop, cx, over, base.as_deref(), None)
}

fn is_line_like(cx: &Rcx, l: &Layer) -> bool {
    cx.sample_allowed.is_none()
        && cx.source_only.is_none()
        && l.visible
        && l.opacity > 0.0
        && l.children.is_none()
        && cx
            .adjust
            .as_ref()
            .and_then(|m| m.get(&l.uid))
            .or(l.adjust.as_ref())
            .is_some_and(|a| match a {
                crate::adjust::Adjust::LineArt(_) | crate::adjust::Adjust::ChromaticAberration(_) => true,
                crate::adjust::Adjust::Details(d) => !d.is_identity(),
                _ => false,
            })
}

fn render_group_over_base(
    layers: &[Layer],
    key: Key,
    backdrop: &mut [[f32; 4]],
    cx: &Rcx,
    over: Option<&LiveOver>,
    base: Option<&[[f32; 4]]>,
    gpu: Option<&dyn LineArtFieldGpu>,
) {
    let mut i = 0usize;
    let mut own_owner: Option<BelowOwner> = None;
    // Быстрый вход для плитки, над которой стоит слоем «линий» (или хроматической
    // аберрацией — что первое в стопке): нижняя стопка этой плитки могла быть уже
    // сосчитана — как соседняя для чужого контура (в этом кадре, `below_neighbor`) или
    // как своя в прошлом кадре (`below_put`). Тогда не сводим её заново (6–8 слоёв,
    // в том числе CMYK/растр), а берём готовое и продолжаем с этого слоя.
    if let Some(base_buf) = base {
        if let Some(li) = layers.iter().position(|l| is_line_like(cx, l)) {
            if li > 0 {
                if let Some(h) = cx.below_hash_memo(&layers[..li], key, base_buf, over) {
                    let mut got = below_get(key, h);
                    if got.is_none() {
                        // Нижнюю стопку прямо сейчас может считать сосед (`below_neighbor`)
                        // или эта же плитка ниже по стопке. Заявляем права первыми: соседи
                        // дождутся нашу запись вместо повторного сведения 6–8 слоёв.
                        let tag = (key, h);
                        let cell: std::sync::Arc<WaitCell> = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
                        if LINE_ART_PROGRESS.put_if_absent(tag, cell.clone()) {
                            own_owner = Some(BelowOwner { tag, cell, finished: false });
                        } else {
                            let existing = LINE_ART_PROGRESS.get(&tag);
                            if let Some(existing) = existing {
                                let (m, cv) = &*existing;
                                let mut done = m.lock().unwrap_or_else(|e| e.into_inner());
                                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
                                let mut spins = 0u32;
                                while !*done {
                                    if spins < 400 {
                                        spins += 1;
                                        drop(done);
                                        std::hint::spin_loop();
                                        done = m.lock().unwrap_or_else(|e| e.into_inner());
                                    } else {
                                        let now = std::time::Instant::now();
                                        if now >= deadline {
                                            break;
                                        }
                                        let (g, _) = cv.wait_timeout(done, deadline - now).unwrap_or_else(|e| e.into_inner());
                                        done = g;
                                    }
                                }
                                drop(done);
                            }
                            got = below_get(key, h);
                        }
                    }
                    if let Some(cached) = got {
                        if cached.len() == backdrop.len() {
                            backdrop.copy_from_slice(&cached);
                            i = li;
                        }
                    }
                }
            }
        }
    }
    while i < layers.len() {
        let base_layer = &layers[i];
        let base_index = i;
        // Слои с обтравкой, лежащие сразу над этим, привязаны к нему.
        let mut end = i + 1;
        if !base_layer.clipping {
            while end < layers.len() && layers[end].clipping {
                end += 1;
            }
        }
        let clips = &layers[i + 1..end];
        i = end;
        if !base_layer.visible || base_layer.opacity <= 0.0 || cx.sample_skip(base_layer) || cx.reference_skip(base_layer) {
            continue;
        }
        if base_layer.children.is_some() && base_layer.pass_through && clips.is_empty() {
            if !touches(base_layer, key) {
                continue;
            }
            let mut inner = backdrop.to_vec();
            let inner_base = has_line_art(base_layer.children.as_deref().unwrap_or(&[])).then(|| inner.to_vec());
            render_group_over_base(base_layer.children.as_deref().unwrap_or(&[]), key, &mut inner, cx, over, inner_base.as_deref(), gpu);
            let k = base_layer.opacity.clamp(0.0, 1.0);
            for (dst, src) in backdrop.iter_mut().zip(inner.iter()) {
                for c in 0..4 {
                    dst[c] += (src[c] - dst[c]) * k;
                }
            }
            continue;
        }
        let adj = cx.adjust.as_ref().and_then(|m| m.get(&base_layer.uid)).or(base_layer.adjust.as_ref());
        if let (Some(a), None) = (adj, &base_layer.children) {
            let pt = prof::on();
            let t0 = std::time::Instant::now();
            if let crate::adjust::Adjust::LineArt(la) = a {
                // «База» нужна только слою контура — здесь, до его наложения; копию 64 КБ на
                // каждую плитку не делаем, берём исходную подложку как есть.
                let base_before = base.expect("LineArt needs the backdrop before the stack");
                // Своя плитка уже сведена до слоя «линий» — это ровно та нижняя стопка,
                // которую просят соседи. Без этой записи каждая новая плитка штриха
                // заставала соседей без кэша и сводила те же слои заново по 2–3 раза.
                if let Some(h) = cx.below_hash_memo(&layers[..base_index], key, base_before, over) {
                    if below_get(key, h).is_none() {
                        below_put(key, h, std::sync::Arc::new(backdrop.to_vec()));
                    }
                }
                if let Some(owner) = own_owner.take() {
                    owner.finish();
                }
                line_art_into(base_layer, la, layers, base_index, key, backdrop, cx, over, base_before, gpu);
                if pt {
                    prof::add(3, t0);
                }
            } else if let crate::adjust::Adjust::ChromaticAberration(ca) = a {
                let base_before = base.expect("ChromaticAberration needs the backdrop before the stack");
                // как и у «линий»: своя плитка уже сведена до этого слоя — это ровно та
                // нижняя стопка, которую просят соседи; кладём в кэш, чтобы не сводить её
                // заново ни в этом кадре, ни в следующих.
                if let Some(h) = cx.below_hash_memo(&layers[..base_index], key, base_before, over) {
                    if below_get(key, h).is_none() {
                        below_put(key, h, std::sync::Arc::new(backdrop.to_vec()));
                    }
                }
                if let Some(owner) = own_owner.take() {
                    owner.finish();
                }
                chromatic_into(base_layer, ca, layers, base_index, key, backdrop, cx, over, base_before, gpu);
                if pt {
                    prof::add(10, t0);
                }
            } else if let crate::adjust::Adjust::Details(d) = a {
                if d.is_identity() {
                    continue;
                }
                let base_before = base.expect("Details needs the backdrop before the stack");
                if let Some(h) = cx.below_hash_memo(&layers[..base_index], key, base_before, over) {
                    if below_get(key, h).is_none() {
                        below_put(key, h, std::sync::Arc::new(backdrop.to_vec()));
                    }
                }
                if let Some(owner) = own_owner.take() {
                    owner.finish();
                }
                details_into(base_layer, d, layers, base_index, key, backdrop, cx, over, base_before, gpu);
                if pt {
                    prof::add(10, t0);
                }
            } else {
                adjust_into(base_layer, a, key, backdrop);
                if pt {
                    prof::add(9, t0);
                }
            }
            continue;
        }
        // Пачка подряд идущих простых обычных слоёв — одним проходом по подложке
        // (одно чтение и одна запись 64 КБ на всю пачку вместо N проходов).
        if clips.is_empty() {
            let mut fx_tiles: Vec<(&[crate::pixel::Px], f32)> = Vec::new();
            let mut fj = base_index;
            while fj < layers.len() {
                let l = &layers[fj];
                if !l.visible
                    || l.opacity <= 0.0
                    || l.clipping
                    || l.adjust.is_some()
                    || cx.sample_skip(l)
                    || cx.reference_skip(l)
                    || l.children.is_some()
                    || l.mask.is_some()
                    || l.effect.is_some()
                    || l.paper.as_ref().is_some_and(|p| p.enabled)
                    || l.styles.is_some()
                    || l.mode != crate::blend::BlendMode::Normal
                    || over.is_some_and(|o| o.uid == l.uid)
                    || (fj + 1 < layers.len() && layers[fj + 1].clipping)
                {
                    break;
                }
                if let Some(t) = l.pixels.tiles.get(&key) {
                    fx_tiles.push((&t.0, l.opacity));
                }
                fj += 1;
            }
            if fx_tiles.len() >= 2 {
                #[cfg(target_arch = "x86_64")]
                let fast = crate::adjust_simd::blend_normal_stack_avx2(backdrop, &fx_tiles);
                #[cfg(not(target_arch = "x86_64"))]
                let fast = false;
                if !fast {
                    for (tile, op) in &fx_tiles {
                        let op = *op;
                        for (dst, p) in backdrop.iter_mut().zip(tile.iter()) {
                            if p[3] == 0 {
                                continue;
                            }
                            let s = to_f32(*p);
                            let sa = s[3] * op;
                            let inv = 1.0 - sa;
                            *dst = [s[0] * op + dst[0] * inv, s[1] * op + dst[1] * inv, s[2] * op + dst[2] * inv, sa + dst[3] * inv];
                        }
                    }
                }
                i = fj;
                continue;
            }
        }
        // обычный слой без маски, эффекта, бумаги, стиля и прикреплённых — прямо из плитки,
        // без промежуточного буфера (самый частый случай: на 4K с десятками слоёв — основное время)
        if clips.is_empty() && base_layer.children.is_none() && base_layer.mask.is_none() && base_layer.effect.is_none() && base_layer.paper.is_none() && base_layer.styles.is_none() {
            let tile = match over.filter(|o| o.uid == base_layer.uid).and_then(|o| o.tiles.get(&key)) {
                Some(t) => t,
                None => {
                    let Some(t) = base_layer.pixels.tiles.get(&key) else { continue };
                    t
                }
            };
            let op = base_layer.opacity;
            if base_layer.mode == crate::blend::BlendMode::Normal {
                #[cfg(target_arch = "x86_64")]
                let fast = crate::adjust_simd::blend_normal_tile_avx2(backdrop, &tile.0, op);
                #[cfg(not(target_arch = "x86_64"))]
                let fast = false;
                if !fast {
                    for (dst, p) in backdrop.iter_mut().zip(tile.0.iter()) {
                        if p[3] == 0 {
                            continue;
                        }
                        let s = to_f32(*p);
                        let sa = s[3] * op;
                        let inv = 1.0 - sa;
                        *dst = [s[0] * op + dst[0] * inv, s[1] * op + dst[1] * inv, s[2] * op + dst[2] * inv, sa + dst[3] * inv];
                    }
                }
            } else {
                for (dst, p) in backdrop.iter_mut().zip(tile.0.iter()) {
                    if p[3] != 0 {
                        *dst = composite(base_layer.mode, *dst, to_f32(*p), op);
                    }
                }
            }
            continue;
        }
        let src = layer_source(base_layer, key, cx, over).or_else(|| styled_near(base_layer, key).then(|| vec![[0.0f32; 4]; TILE_LEN]));
        let Some(mut src) = src else { continue };
        // эффект и бумага — до прикреплённых слоёв (бумага сверена со сведённой картинкой образца)
        crate::effects::apply(base_layer, key, &mut src, cx.size, cx.fx);
        apply_paper(base_layer, key, &mut src, cx);
        crate::style::overlay(base_layer, &mut src);
        for clip in clips.iter().filter(|c| c.visible && c.opacity > 0.0 && !cx.sample_skip(c) && !cx.reference_skip(c)) {
            let clip_adj = cx.adjust.as_ref().and_then(|m| m.get(&clip.uid)).or(clip.adjust.as_ref());
            if let (Some(a), None) = (clip_adj, &clip.children) {
                // коррекция с обтравкой — только рисунок слоя под ней
                adjust_into(clip, a, key, &mut src);
                continue;
            }
            let Some(mut top) = layer_source(clip, key, cx, over) else { continue };
            crate::effects::apply(clip, key, &mut top, cx.size, cx.fx);
            apply_paper(clip, key, &mut top, cx);
            for (b, t) in src.iter_mut().zip(top.iter()) {
                if b[3] <= 0.0 || t[3] <= 0.0 {
                    continue;
                }
                // Цвет основы считаем непрозрачным, накладываем на него слой, альфу основы сохраняем.
                let a = b[3];
                let opaque = [b[0] / a, b[1] / a, b[2] / a, 1.0];
                let mixed = composite(clip.mode, opaque, *t, clip.opacity);
                *b = [mixed[0] * a, mixed[1] * a, mixed[2] * a, a];
            }
        }
        // обводка, тень, свечение — под рисунком вместе с прикреплёнными слоями
        crate::style::outer(base_layer, key, &mut src);
        for (dst, s) in backdrop.iter_mut().zip(src.iter()) {
            if s[3] > 0.0 {
                *dst = composite(base_layer.mode, *dst, *s, base_layer.opacity);
            }
        }
    }
}

/// Сведение группы слоёв без заместителей (для сохранения и остальных показов).
fn render_group(layers: &[Layer], key: Key, backdrop: &mut [[f32; 4]], cx: &Rcx) {
    render_group_over(layers, key, backdrop, cx, None)
}

/// Общие параметры коррекции для GPU-сведения: непрозрачность, режим наложения и маска слоя.
/// `uid` нужен только как ключ плиток маски в атласе (он не совпадает с ключом пикселей слоя).
#[derive(Clone, Copy)]
pub struct GpuAdj<'a> {
    pub uid: u64,
    pub opacity: f32,
    pub mode: u32,
    pub mask: Option<&'a crate::tile::MaskMap>,
}

/// Слои для сведения на видеокарте: обычный слой (слой, номер режима, непрозрачность)
/// или поддерживаемая shader'ом коррекция с общими параметрами слоя.
pub struct GpuClip<'a> {
    pub layer: &'a Layer,
    pub mode: u32,
    pub opacity: f32,
}

pub enum GpuOp<'a> {
    Layer(&'a Layer, u32, f32),
    /// Группа «обтравки»: база (обычный слой) и прикреплённые к ней слои.
    ClipGroup { base: &'a Layer, mode: u32, opacity: f32, clips: Vec<GpuClip<'a>> },
    Brightness { brightness: i32, contrast: i32, adj: GpuAdj<'a> },
    Curves { luts: std::sync::Arc<crate::curves::CurveLuts>, adj: GpuAdj<'a> },
    Cmyk(crate::adjust_fx::CmykScreen, GpuAdj<'a>),
    Halftone(crate::adjust_fx::Halftone, GpuAdj<'a>),
    LineArt(crate::adjust_fx::LineArt, GpuAdj<'a>),
    Details(crate::adjust::Details, GpuAdj<'a>),
    /// «色散» с режимом наложения/непрозрачностью слоя (цепочечный GPU-проход).
    Chroma { ca: crate::adjust::ChromaticAberration, adj: GpuAdj<'a> },
    /// Точечная коррекция с произвольным режимом наложения и непрозрачностью (уровни,
    /// тон/насыщенность, градиентная карта, инверсия, постеризация, порог, цветовой
    /// баланс, яркость/контраст с глубиной цвета).
    Point { adjust: crate::adjust::Adjust, adj: GpuAdj<'a> },
}
pub type GpuStack<'a> = Vec<GpuOp<'a>>;

/// Радиус выборки «线条强化» (10 px) и предельный суммарный запас цепочечного GPU-прохода.
pub const GPU_LINEART_MARGIN: i32 = 10;
/// Предельный суммарный запас цепочечного GPU-прохода. Размер чанка в рендерере
/// подбирается под лимит storage-binding, поэтому большие запасы (до 1024 px) больше не
/// сбрасывают стек на CPU; ограничение защищает лишь от нереалистично больших сумм.
pub const GPU_CHAIN_MAX_MARGIN: i32 = 1024;

/// Пиксель после наложения краски `rgb` с долей `m` (0..=ONE): «поверх»; при сохранении
/// непрозрачности — только цвет, альфа прежняя.
pub(crate) fn blend_paint(px: Px, rgb: [u8; 3], m: u32, preserve: bool) -> Px {
    let color = rgb.map(|c| (c as u32 * ONE + 127) / 255);
    let inv = ONE - m;
    let mut out = px;
    if preserve {
        let a = px[3] as u32;
        for i in 0..3 {
            let src = color[i] * a / ONE;
            out[i] = ((src * m + px[i] as u32 * inv + ONE / 2) / ONE) as u16;
        }
    } else {
        for i in 0..3 {
            out[i] = ((color[i] * m + px[i] as u32 * inv + ONE / 2) / ONE) as u16;
        }
        out[3] = (m + (px[3] as u32 * inv + ONE / 2) / ONE).min(ONE) as u16;
    }
    out
}
#[cfg(test)]
mod smoke_tests {
    use super::*;

    /// Фиктивное «устройство»: поле считается тем же CPU-ядром, что и в запасе.
    struct CpuFieldMock;
    impl LineArtFieldGpu for CpuFieldMock {
        fn field(&self, padded: &[[f32; 4]], pw: usize, ph: usize, ox: usize, oy: usize, w: usize, h: usize, thickness: f32) -> Option<Vec<f32>> {
            Some(crate::adjust_fx::line_art_field(padded, pw, ph, ox, oy, w, h, thickness))
        }
        fn field_many(&self, qs: &[FieldQuery<'_>]) -> Vec<Option<Vec<f32>>> {
            qs.iter().map(|q| self.field(q.padded, q.pw, q.ph, q.ox, q.oy, q.w, q.h, q.thickness)).collect()
        }
    }

    #[test]
    fn spatial_reach_tracks_visible_spatial_layers() {
        let canvas = (2048u32, 2048u32);
        let base = Layer::new("base");
        assert_eq!(spatial_reach_px(&[base], canvas), 0);

        let mut chroma = Layer::new("chroma");
        chroma.adjust = Some(crate::adjust::Adjust::ChromaticAberration(crate::adjust::ChromaticAberration {
            strength: 100.0,
            edge_sharpen: 100.0,
            angle: 27.0,
            corner_boost: 500.0,
            dynamic_blur: 100.0,
        }));
        let r_max = spatial_reach_px(&[chroma.clone()], canvas);
        assert_eq!(r_max, 586, "actual shader maximum after corner normalization and 4x offset");
        assert_eq!(style_ring(&[chroma.clone()], canvas), 10);
        chroma.visible = false;
        assert_eq!(spatial_reach_px(&[chroma], canvas), 0, "hidden adjustment must not invalidate neighbours");

        let mut line = Layer::new("line");
        line.adjust = Some(crate::adjust::Adjust::LineArt(crate::adjust::LineArt::default()));
        assert_eq!(spatial_reach_px(&[line], canvas), GPU_LINEART_MARGIN);

        let mut details = Layer::new("details");
        details.adjust = Some(crate::adjust::Adjust::Details(crate::adjust::Details::default()));
        assert_eq!(spatial_reach_px(&[details], canvas), crate::adjust::details_field_margin((2048, 2048)));

        let mut fringe = Layer::new("fringe");
        fringe.effect = Some(crate::effects::Effect::Fringe { kind: *b"watr", width: 15, strength: 100 });
        assert_eq!(spatial_reach_px(&[fringe], canvas), 15);
    }

    /// Двухфазный показ пачки (`render_tiles_with`: одна пачка полей + наложение) обязан
    /// давать тот же результат, что и поштучный `render_tile_with`.
    #[test]
    fn two_phase_tiles_match_single_tile_render() {
        fn build() -> Document {
            let mut doc = Document::new(192, 128);
            doc.layers.clear();
            let mut bottom = Layer::new("bottom");
            let mut px = vec![from_f32([0.7, 0.5, 0.3, 1.0]); 192 * 128];
            for y in 0..128 {
                for x in 0..192 {
                    if (x / 24 + y / 16) % 3 == 0 {
                        px[y * 192 + x] = from_f32([0.05, 0.08, 0.12, 1.0]);
                    }
                }
            }
            bottom.pixels.write_rect(0, 0, 192, 128, &px);
            let mut mid = Layer::new("mid");
            mid.opacity = 0.65;
            let mut px2 = vec![[0u16; 4]; 192 * 128];
            for y in 20..110 {
                for x in 10..180 {
                    if (x * 3 + y * 5) % 7 != 0 {
                        px2[y * 192 + x] = from_f32([0.1, 0.8, 0.2, 1.0]);
                    }
                }
            }
            mid.pixels.write_rect(0, 0, 192, 128, &px2);
            let mut cmyk = Layer::new("cmyk");
            cmyk.adjust = Some(crate::adjust::Adjust::CmykScreenPrint(Default::default()));
            let mut halftone = Layer::new("halftone");
            halftone.adjust = Some(crate::adjust::Adjust::Halftone(Default::default()));
            let mut line = Layer::new("line");
            let mut la = crate::adjust::LineArt::default();
            la.thickness = 9.0;
            line.adjust = Some(crate::adjust::Adjust::LineArt(la));
            let mut top = Layer::new("top");
            top.opacity = 0.5;
            let mut px3 = vec![[0u16; 4]; 192 * 128];
            for y in 0..128 {
                for x in 0..192 {
                    if x > 100 && y % 5 < 2 {
                        px3[y * 192 + x] = from_f32([0.9, 0.1, 0.6, 1.0]);
                    }
                }
            }
            top.pixels.write_rect(0, 0, 192, 128, &px3);
            doc.layers.push(bottom);
            doc.layers.push(mid);
            doc.layers.push(cmyk);
            doc.layers.push(halftone);
            doc.layers.push(line);
            doc.layers.push(top);
            doc
        }
        let keys: Vec<Key> = (0..2).flat_map(|y| (0..3).map(move |x| (x, y))).collect();
        let batch_doc = build();
        set_line_art_field_gpu(Some(std::sync::Arc::new(CpuFieldMock)));
        let batch_r = batch_doc.display_render();
        set_line_art_field_gpu(None);
        let batch = batch_doc.render_tiles_with(&keys, &batch_r);
        let single_doc = build();
        let single_r = single_doc.display_render();
        for (i, k) in keys.iter().enumerate() {
            let one = single_doc.render_tile_with(*k, &single_r);
            assert_eq!(batch[i], one, "плитка {k:?} двухфазного показа отличается");
        }
    }

    #[test]
    fn history_tile_compression_roundtrips_pixels() {
        let mut doc = Document::new(128, 128);
        let path = vec![0usize];
        let mut px = vec![[0u16; 4]; 128 * 128];
        for y in 0..128 {
            for x in 0..128 {
                let a = if (x + y) % 17 == 0 { 0 } else { ONE as u16 };
                px[y * 128 + x] = [(x as u16 * 257) & 0x7fff, (y as u16 * 257) & 0x7fff, ((x + y) as u16 * 129) & 0x7fff, a];
            }
        }
        doc.layers[0].pixels.write_rect(0, 0, 128, 128, &px);
        let before = doc.layers[0].pixels.clone();
        let backup: TileBackup = before.tiles.iter().map(|(k, t)| (*k, Some(t.clone()))).collect();
        let raw: usize = backup.len() * TILE_LEN * 8;
        // Пишем другой цвет, как будто штрих уже лёг на слой.
        doc.layers[0].pixels.write_rect(0, 0, 128, 128, &vec![[0x1234, 0x2345, 0x3456, ONE as u16]; 128 * 128]);
        doc.commit_tiles_many(vec![(path, backup)]);
        let packed = doc.undo.last().map_or(0, |e| e.bytes());
        eprintln!("history tile pack: {packed} bytes vs {raw} raw");
        assert!(packed > 0);
        assert_eq!(doc.undo_steps(), 1);
        doc.undo().expect("undo must restore the backup");
        assert_eq!(doc.layers[0].pixels, before);
    }

    #[test]
    fn line_art_flatten_does_not_hang() {
        let mut doc = Document::new(128, 96);
        doc.layers.clear();
        let mut base = Layer::new("base");
        let mut px = vec![from_f32([0.5, 0.5, 0.5, 1.0]); 128 * 96];
        for y in 0..96 {
            for x in 64..128 {
                px[y * 128 + x] = from_f32([0.02, 0.02, 0.02, 1.0]);
            }
        }
        base.pixels.write_rect(0, 0, 128, 96, &px);
        let mut la = Layer::new("line");
        la.adjust = Some(crate::adjust::Adjust::LineArt(crate::adjust::LineArt::default()));
        doc.layers.push(base);
        doc.layers.push(la);
        let rgba = doc.flatten();
        assert_eq!(rgba.len(), 128 * 96 * 4);
    }

    #[test]
    fn cmyk_adjustment_prints_on_white_paper_not_the_transparent_canvas() {
        let mut doc = Document::new(64, 64);
        doc.layers.clear();
        doc.background = None;
        let mut adj = Layer::new("CMYK");
        adj.adjust = Some(crate::adjust::Adjust::CmykScreenPrint(crate::adjust::CmykScreen::default()));
        doc.layers.push(adj);
        let tile = doc.render_tile((0, 0));
        for y in 0..TILE {
            for x in 0..TILE {
                let i = (y * TILE + x) as usize;
                assert_eq!(&tile[i * 4..i * 4 + 4], &[255, 255, 255, 255], "CMYK must lay white paper at {x},{y}");
            }
        }
    }

    #[test]
    fn line_art_adjustment_prints_on_white_paper_too() {
        let mut doc = Document::new(64, 64);
        doc.layers.clear();
        doc.background = None;
        let mut adj = Layer::new("LineArt");
        adj.adjust = Some(crate::adjust::Adjust::LineArt(crate::adjust::LineArt::default()));
        doc.layers.push(adj);
        // обычный слой без краски в этой плитке не должен возвращать шашку
        let mut art = Layer::new("art");
        art.pixels = ColorMap::new();
        doc.layers.insert(0, art);
        let tile = doc.render_tile((0, 0));
        for y in 0..TILE {
            for x in 0..TILE {
                let i = (y * TILE + x) as usize;
                assert_eq!(&tile[i * 4..i * 4 + 4], &[255, 255, 255, 255], "LineArt must lay white paper at {x},{y}");
            }
        }
    }

    #[test]
    fn hidden_adjustment_leaves_the_canvas_transparent() {
        let mut doc = Document::new(64, 64);
        doc.layers.clear();
        doc.background = None;
        let mut adj = Layer::new("CMYK");
        adj.adjust = Some(crate::adjust::Adjust::CmykScreenPrint(crate::adjust::CmykScreen::default()));
        adj.visible = false;
        doc.layers.push(adj);
        let tile = doc.render_tile((0, 0));
        for y in 0..TILE {
            for x in 0..TILE {
                let i = (y * TILE + x) as usize;
                let expected = to_rgba8(from_f32(doc.display_bg(x, y)));
                assert_eq!(&tile[i * 4..i * 4 + 4], &expected, "hidden CMYK must not paint paper at {x},{y}");
            }
        }
    }

    #[test]
    fn non_print_adjustment_keeps_the_transparent_canvas() {
        let mut doc = Document::new(64, 64);
        doc.layers.clear();
        doc.background = None;
        let mut adj = Layer::new("Invert");
        adj.adjust = Some(crate::adjust::Adjust::Invert);
        doc.layers.push(adj);
        let tile = doc.render_tile((0, 0));
        for y in 0..TILE {
            for x in 0..TILE {
                let i = (y * TILE + x) as usize;
                let bg = doc.display_bg(x, y);
                let expected = to_rgba8(from_f32(bg));
                assert_eq!(&tile[i * 4..i * 4 + 4], &expected, "checkerboard at {x},{y} must stay untouched");
            }
        }
    }

    #[test]
    fn chromatic_and_color_balance_show_paper_not_checkerboard() {
        for adjust in [
            crate::adjust::Adjust::ChromaticAberration(crate::adjust::ChromaticAberration::default()),
            crate::adjust::Adjust::ColorBalance(crate::adjust::ColorBalance::default()),
        ] {
            let mut doc = Document::new(64, 64);
            doc.layers.clear();
            doc.background = None;
            let mut adj = Layer::new("adjust");
            adj.adjust = Some(adjust);
            doc.layers.push(adj);
            let tile = doc.render_tile((0, 0));
            for y in 0..TILE {
                for x in 0..TILE {
                    let i = (y * TILE + x) as usize;
                    assert_eq!(&tile[i * 4..i * 4 + 4], &[255, 255, 255, 255], "paper at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn chromatic_tiles_have_no_visible_seams() {
        let mut doc = Document::new(128, 128);
        doc.layers.clear();
        doc.background = None;
        let mut paint = Layer::new("paint");
        for y in 0..128 {
            for x in 0..128 {
                paint.pixels.set(x, y, from_f32([x as f32 / 127.0, y as f32 / 127.0, 0.45, 1.0]));
            }
        }
        doc.layers.push(paint);
        let mut adj = Layer::new("chromatic");
        adj.adjust = Some(crate::adjust::Adjust::ChromaticAberration(crate::adjust::ChromaticAberration::default()));
        doc.layers.push(adj);
        let a = doc.render_tile((0, 0));
        let b = doc.render_tile((1, 0));
        let c = doc.render_tile((0, 1));
        let mut worst = 0i32;
        for y in 0..TILE {
            let i = (y * TILE + TILE - 1) as usize;
            let j = (y * TILE) as usize;
            for ch in 0..3 {
                worst = worst.max((a[i * 4 + ch] as i32 - b[j * 4 + ch] as i32).abs());
            }
        }
        for x in 0..TILE {
            let i = ((TILE - 1) * TILE + x) as usize;
            let j = x as usize;
            for ch in 0..3 {
                worst = worst.max((a[i * 4 + ch] as i32 - c[j * 4 + ch] as i32).abs());
            }
        }
        assert!(worst <= 12, "шов между плитками: {worst}");
    }

    #[test]
    fn blank_under_pointwise_adjusts_matches_render() {
        let adjust = |i: usize| match i {
            0 => crate::adjust::Adjust::BrightnessContrast(crate::filters::BrightnessContrast { brightness: 40, contrast: 20, depth: 0 }),
            1 => crate::adjust::Adjust::BrightnessContrast(crate::filters::BrightnessContrast { brightness: -35, contrast: -40, depth: 30 }),
            2 => crate::adjust::Adjust::Invert,
            3 => crate::adjust::Adjust::Levels(crate::filters::Levels::default()),
            4 => crate::adjust::Adjust::Posterize(4),
            5 => crate::adjust::Adjust::Threshold(128),
            6 => match crate::adjust::Adjust::gradient_default() {
                    crate::adjust::Adjust::GradientMap(stops) => crate::adjust::Adjust::GradientMap(stops),
                    _ => unreachable!(),
                },
            7 => crate::adjust::Adjust::HueSaturation(crate::filters::HueSaturation { hue: 30, saturation: 20, luminance: -10, colorize: false }),
            8 => crate::adjust::Adjust::ColorBalance(crate::adjust::ColorBalance::default()),
            _ => crate::adjust::Adjust::Unsupported("x".into()),
        };
        // (код фона, цвет) — непрозрачные листы, ровные прозрачные фоны и шашка
        let backgrounds = [
            (0x01, [0, 0, 0]),
            (0x11, [0, 0, 0]),
            (0x21, [0, 0, 0]),
            (0x00, [0, 0, 0]),
            (0x10, [0, 0, 0]),
            (0x20, [0, 0, 0]),
            (0x30, [0, 0, 0]),
            (0x40, [17, 200, 90]),
        ];
        for &(code, color) in &backgrounds {
            for i in 0..10 {
                let mut doc = Document::new(64, 64);
                doc.layers.clear();
                doc.set_background(code, color);
                let mut adj = Layer::new("adj");
                adj.adjust = Some(adjust(i));
                doc.layers.push(adj);
                let mut r = doc.display_render();
                let checker = code & 0xf == 0 && matches!(code >> 4, 0 | 1) && i != 8;
                assert_eq!(r.blank.is_none(), checker, "blank flag for code {code:#x}, adjust {i}");
                let fast = doc.render_tile_with((0, 0), &r);
                r.blank = None;
                let full = doc.render_tile_with((0, 0), &r);
                assert_eq!(fast, full, "blank fast path differs at code {code:#x}, adjust {i}");
            }
        }
    }

    #[test]
    fn brightness_fast_matches_scalar() {
        let params = [(40, 20), (-35, -40), (0, 0), (100, 100), (-100, -100)];
        let mut samples: Vec<Px> = Vec::new();
        for q in 0..=ONE as u16 {
            samples.push([q, q, q, ONE as u16]);
        }
        samples.push([0, 123, 32768, ONE as u16]);
        for &(brightness, contrast) in &params {
            let lut = brightness_lut(brightness, contrast);
            let bc = crate::filters::BrightnessContrast { brightness, contrast, depth: 0 };
            for q in 0..=ONE as u16 {
                let src = [q, 0, ONE as u16, ONE as u16];
                let got = bc.apply(src);
                assert_eq!(lut[q as usize], got[0], "lut mismatch b={brightness} c={contrast} q={q}");
            }
        }
        let mut buf = vec![[0.0f32; 4]; TILE_LEN];
        for (i, px) in buf.iter_mut().enumerate() {
            match i % 5 {
                0 => *px = [(i as f32 * 0.00037) % 1.0, (i as f32 * 0.0011) % 1.0, (i as f32 * 0.00071) % 1.0, 1.0],
                1 => {
                    let a = 0.25 + (i % 7) as f32 * 0.1;
                    *px = [a * 0.3, a * 0.6, a * 0.9, a];
                }
                2 => *px = [0.0, 0.0, 0.0, 0.0],
                3 => *px = [1.0, 1.0, 1.0, 1.0],
                _ => *px = [0.0001 * (i % 997) as f32, 0.0002 * (i % 503) as f32, 0.0003 * (i % 251) as f32, 1.0],
            }
        }
        for &(brightness, contrast) in &params {
            for depth in [0, 25] {
                let mut layer = Layer::new("bc");
                layer.mode = crate::blend::BlendMode::Normal;
                layer.opacity = 1.0;
                let adj = crate::adjust::Adjust::BrightnessContrast(crate::filters::BrightnessContrast { brightness, contrast, depth });
                let mut fast = buf.clone();
                adjust_into(&layer, &adj, (0, 0), &mut fast);
                // Эталон — прежний скалярный путь (без таблицы).
                let mut slow = buf.clone();
                for (i, b) in slow.iter_mut().enumerate() {
                    if b[3] <= 0.0 {
                        continue;
                    }
                    let al = b[3];
                    let x = i as i32 % TILE;
                    let y = i as i32 / TILE;
                    let a2 = match &adj {
                        // для depth != 0 быстрого пути нет — считаем тем же apply_at
                        _ => adj.apply_at(from_f32(*b), x, y),
                    };
                    let adjf = to_f32(a2);
                    let opaque = [b[0] / al, b[1] / al, b[2] / al, 1.0];
                    let top = [adjf[0] / al, adjf[1] / al, adjf[2] / al, 1.0];
                    let mixed = composite(layer.mode, opaque, top, layer.opacity);
                    *b = [mixed[0] * al, mixed[1] * al, mixed[2] * al, al];
                }
                for (i, (f, s)) in fast.iter().zip(slow.iter()).enumerate() {
                    assert_eq!(f.map(f32::to_bits), s.map(f32::to_bits), "fast path differs at {i} b={brightness} c={contrast} depth={depth}");
                }
            }
        }
    }

    #[test]
    fn adjust_snapshot_freezes_parameters_for_pass() {
        let mut doc = Document::new(64, 64);
        doc.layers.clear();
        let mut layer = Layer::new("paint");
        let mut px = ColorMap::new();
        let tile = px.tile_mut((0, 0));
        for (i, dst) in tile.0.iter_mut().enumerate() {
            let a = if i % 3 == 0 { 255 } else { (i % 256) as u8 };
            *dst = crate::pixel::from_rgba8([(i % 256) as u8, ((i * 7) % 256) as u8, ((i * 13) % 256) as u8, a]);
        }
        layer.pixels = px;
        doc.layers.push(layer);
        let mut adj = Layer::new("adj");
        adj.adjust = Some(crate::adjust::Adjust::BrightnessContrast(crate::filters::BrightnessContrast { brightness: 40, contrast: 0, depth: 0 }));
        doc.layers.push(adj);
        let snap = std::sync::Arc::new(doc.adjust_snapshot());
        let old = doc.render_tile_with((0, 0), &doc.display_render_with(Some(snap.clone())));
        // меняем параметры «на лету», как при перетаскивании ползунка
        if let Some(crate::adjust::Adjust::BrightnessContrast(bc)) = doc.layers[1].adjust.as_mut() {
            bc.brightness = -40;
        }
        let frozen = doc.render_tile_with((0, 0), &doc.display_render_with(Some(snap)));
        let live = doc.render_tile((0, 0));
        assert_eq!(frozen, old, "snapshot pass must keep original parameters");
        assert_ne!(live, old, "live doc must use new parameters");
    }

    fn xiaop_paper() -> crate::paper::Paper {
        let rgba: Vec<u8> = (0..16 * 16).flat_map(|i| {
            let v = if i % 3 == 0 { 180 } else { 230 };
            [v, v, v, 255]
        }).collect();
        crate::paper::Paper {
            name: "t".into(),
            enabled: true,
            strength: 100,
            scale: 100,
            flag: 0,
            texture: Some(std::sync::Arc::new(crate::paper::PaperTexture::from_rgba(16, 16, &rgba).unwrap())),
            rotation: 0.0,
            tex_color: crate::paper::TexColorMode::Mono,
            color_mode: crate::paper::PaperColorMode::XiaoP,
            curve: crate::paper::default_curve(),
        }
    }

    #[test]
    fn sample_current_and_below_unadjusted_ignores_adjust_and_canvas_paper() {
        let mut doc = Document::new(96, 96);
        doc.background = None;
        doc.layers.clear();
        let mut bottom = Layer::new("bottom");
        bottom.pixels.set(10, 10, crate::pixel::from_rgba8([200, 40, 20, 255]));
        bottom.pixels.set(11, 10, crate::pixel::from_rgba8([200, 40, 20, 128]));
        bottom.pixels.set(12, 10, crate::pixel::from_rgba8([200, 40, 20, 8]));
        doc.layers.push(bottom);
        let mut top = Layer::new("top");
        top.pixels.set(10, 10, crate::pixel::from_rgba8([30, 180, 90, 255]));
        // верхний слой не перекрывает полупрозрачный край нижнего
        doc.layers.push(top);
        let sel_bottom = vec![0usize];
        let sel_top = vec![1usize];

        // Текущий и нижние: selected=0 видит только нижний, selected=1 — оба.
        let before_opaque = doc.sample_current_and_below_unadjusted(&sel_bottom, 10, 10).unwrap();
        let before_edge = doc.sample_current_and_below_unadjusted(&sel_bottom, 11, 10).unwrap();
        let before_edge8 = doc.sample_current_and_below_unadjusted(&sel_bottom, 12, 10).unwrap();
        assert_eq!(before_opaque[3], 255);
        assert!(before_opaque[0] > 180 && before_opaque[1] < 70, "нижний слой: {before_opaque:?}");
        assert_eq!(before_edge[3], 128);
        assert!(before_edge[0] > 180 && before_edge[1] < 70, "полупрозрачный край: {before_edge:?}");
        assert_eq!(before_edge8[3], 8);
        let top_sample = doc.sample_current_and_below_unadjusted(&sel_top, 10, 10).unwrap();
        assert!(top_sample[1] > 160 && top_sample[0] < 60, "выбран верхний слой: {top_sample:?}");
        // прозрачное место: альфа 0, вне холста — None
        assert_eq!(doc.sample_current_and_below_unadjusted(&sel_top, 40, 40).unwrap()[3], 0);
        assert!(doc.sample_current_and_below_unadjusted(&sel_top, 96, 10).is_none());

        // Добавляем коррекции и холстовую текстуру «小p»: проба не меняется и не становится прозрачной.
        let adjusts: [crate::adjust::Adjust; 5] = [
            crate::adjust::Adjust::BrightnessContrast(crate::filters::BrightnessContrast { brightness: 60, contrast: 40, depth: 0 }),
            crate::adjust::Adjust::Curves(Default::default()),
            crate::adjust::Adjust::CmykScreenPrint(Default::default()),
            crate::adjust::Adjust::LineArt(Default::default()),
            crate::adjust::Adjust::ColorBalance(Default::default()),
        ];
        for a in adjusts {
            let mut adj = Layer::new("adj");
            adj.adjust = Some(a);
            doc.layers.push(adj);
        }
        doc.canvas_paper = Some(xiaop_paper());
        assert_eq!(doc.sample_current_and_below_unadjusted(&sel_bottom, 10, 10).unwrap(), before_opaque);
        assert_eq!(doc.sample_current_and_below_unadjusted(&sel_bottom, 11, 10).unwrap(), before_edge);
        assert_eq!(doc.sample_current_and_below_unadjusted(&sel_bottom, 12, 10).unwrap(), before_edge8);
    }

    #[test]
    fn sample_patch_matches_per_pixel_sample_and_clamps_to_edges() {
        let mut doc = Document::new(40, 40);
        doc.background = None;
        doc.layers.clear();
        let mut low = Layer::new("low");
        for y in 0..40 {
            for x in 0..40 {
                low.pixels.set(x, y, crate::pixel::from_rgba8([(x * 6) as u8, (y * 6) as u8, ((x + y) * 3) as u8, if (x + y) % 4 == 0 { 120 } else { 255 }]));
            }
        }
        doc.layers.push(low);
        // участок 8×8 с центром у левого верхнего края: точки вне холста повторяют крайний пиксель
        let patch = doc.sample_patch_current_and_below_unadjusted(&[0], -3, -2, 8, 8);
        assert_eq!(patch.len(), 64);
        for yy in 0..8 {
            for xx in 0..8 {
                let sx = (xx as i32 - 3).clamp(0, 39);
                let sy = (yy as i32 - 2).clamp(0, 39);
                let want = crate::pixel::to_rgba8(low_px(&doc, sx, sy));
                assert_eq!(patch[yy * 8 + xx], want, "({xx},{yy})");
            }
        }
        // большой участок через несколько плиток и за правым нижним краем
        let big = doc.sample_patch_current_and_below_unadjusted(&[0], 30, 30, 20, 12);
        assert_eq!(big.len(), 240);
        for (i, &px) in big.iter().enumerate() {
            let (xx, yy) = ((i % 20) as i32, (i / 20) as i32);
            let sx = (30 + xx).clamp(0, 39);
            let sy = (30 + yy).clamp(0, 39);
            assert_eq!(px, crate::pixel::to_rgba8(low_px(&doc, sx, sy)), "cell {i}");
        }
        // если выбранного слоя нет — пустые пиксели (как и одиночная проба возвращает None)
        assert!(doc.sample_patch_current_and_below_unadjusted(&[9], 0, 0, 2, 2).iter().all(|p| p[3] == 0));
        fn low_px(doc: &Document, x: i32, y: i32) -> crate::pixel::Px {
            doc.layers[0].pixels.get(x, y)
        }
    }

    #[test]
    fn sample_unadjusted_respects_group_order() {
        let mut doc = Document::new(64, 64);
        doc.background = None;
        doc.layers.clear();
        let mut low = Layer::new("low");
        low.pixels.set(5, 5, crate::pixel::from_rgba8([10, 20, 30, 255]));
        doc.layers.push(low);
        let mut a = Layer::new("a");
        a.pixels.set(5, 5, crate::pixel::from_rgba8([220, 20, 20, 255]));
        let mut b = Layer::new("b");
        b.pixels.set(5, 5, crate::pixel::from_rgba8([20, 220, 20, 255]));
        let mut folder = Layer::folder("g", vec![a, b]);
        folder.opacity = 0.5;
        doc.layers.push(folder);
        let mut above = Layer::new("above");
        above.pixels.set(5, 5, crate::pixel::from_rgba8([20, 20, 220, 255]));
        doc.layers.push(above);
        // папка [a, b]: выбран a -> только a (без b) поверх low; выше папки — не берётся
        let only_a = doc.sample_current_and_below_unadjusted(&[1, 0], 5, 5).unwrap();
        // a поверх low с opacity 0.5 папки
        let expect_a = composite(crate::blend::BlendMode::Normal, [10.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 1.0], [220.0 / 255.0, 20.0 / 255.0, 20.0 / 255.0, 1.0], 0.5);
        let expect_a = to_rgba8(from_f32(expect_a));
        for c in 0..4 {
            assert!((only_a[c] as i32 - expect_a[c] as i32).abs() <= 1, "a={only_a:?} expect={expect_a:?}");
        }
        // выбран b -> a и b (b сверху)
        let both = doc.sample_current_and_below_unadjusted(&[1, 1], 5, 5).unwrap();
        assert!(both[1] > both[0] && both[1] > 100, "b сверху: {both:?}");
        // выбран верхний слой — видно синий
        let top = doc.sample_current_and_below_unadjusted(&[2], 5, 5).unwrap();
        assert!(top[2] > 200, "верхний слой: {top:?}");
    }
}
