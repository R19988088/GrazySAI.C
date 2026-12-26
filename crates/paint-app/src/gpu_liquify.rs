//! Пластика (liquify) на видеокарте.
//!
//! Как в C3: при включении инструмента пиксели целевых слоёв целиком уходят в кэш видеопамяти
//! (атлас 64-пиксельных плиток), поле смещения живёт там же. Движение мыши только дописывает
//! поле смещения и пересчитывает затронутые плитки на GPU; процессор получает готовые пиксели
//! обратно и показывает их, но сам ничего не интерполирует. Запись в историю — одна, при смене
//! инструмента (или при закрытии вкладки); отмена возвращает исходные пиксели.
//!
//! Каждый слой держит собственный плотно упакованный атлас: это снимает прежний предел
//! 4096 плиток на все слои (A3 300 dpi — уже 4290 плиток на один полный слой) и не тратит
//! квадрат 4096×4096 на маленькие холсты. Поле смещения тоже упаковано плотно и не держит
//! вторую полную копию: обновлённые плитки пишутся во временный буфер и переносятся в поле.
//! Чтение результата с GPU одно на шаг (сразу по всем слоям), результат упаковывается в
//! 8 байт на точку и копируется в плитки без поточечной конвертации.

use eframe::wgpu;
use eframe::wgpu::util::DeviceExt;
use paint_core::pixel::Px;
use paint_core::tile::{ColorMap, Key, Tile};
use paint_core::Document;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::sync::Arc;

const TILE: i32 = 64;
const TILE_LEN: usize = 4096;
const TILE_BYTES: usize = TILE_LEN * 8;

const SHADER: &str = r#"
struct U {
    // center.xy, pointer delta.xy
    cd: vec4<f32>,
    // radius, hard radius, strength, mode (0 — сдвиг, 1 — расширение, 2 — сжатие)
    pr: vec4<f32>,
    // canvas w, h, tiles x, tiles y
    cv: vec4<u32>,
    // unused, layer atlas slots per row, unused, displacement atlas slots per row
    at: vec4<u32>,
};

fn layer_xy(u: U, slot: u32, local: vec2<i32>) -> vec2<i32> {
    return vec2<i32>(i32(slot % u.at.y) * 64 + local.x, i32(slot / u.at.y) * 64 + local.y);
}

fn disp_xy(u: U, slot: u32, local: vec2<i32>) -> vec2<i32> {
    return vec2<i32>(i32(slot % u.at.w) * 64 + local.x, i32(slot / u.at.w) * 64 + local.y);
}

fn brush_delta(u: U, g: vec2<i32>) -> vec2<f32> {
    let point = vec2<f32>(f32(g.x) + 0.5, f32(g.y) + 0.5);
    let d = point - u.cd.xy;
    let distance = length(d);
    if (distance > u.pr.x) { return vec2<f32>(0.0); }
    let feather = max(1.0, u.pr.x - u.pr.y);
    var weight = 1.0;
    if (distance > u.pr.y) {
        let t = clamp((distance - u.pr.y) / feather, 0.0, 1.0);
        weight = 1.0 - t * t * (3.0 - 2.0 * t);
    }
    let falloff = weight * 0.82 * clamp(u.pr.z, 0.0, 1.0);
    if (u.pr.w < 0.5) { return -u.cd.zw * falloff; }
    let sign = select(-1.0, 1.0, u.pr.w < 1.5);
    var normal = vec2<f32>(0.0);
    if (distance > 1e-5) { normal = d / distance; }
    return -normal * sign * falloff * 6.0;
}

// Чистка поля смещения при включении инструмента.
@group(0) @binding(0) var clear_dst: texture_storage_2d<rg32float, write>;
@group(0) @binding(1) var<uniform> clear_u: vec4<u32>;
@compute @workgroup_size(8, 8, 1)
fn clear(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let p = vec2<i32>(i32(w.x * 8u + l.x), i32(w.y * 8u + l.y));
    if (p.x >= i32(clear_u.x) || p.y >= i32(clear_u.y)) { return; }
    textureStore(clear_dst, p, vec4<f32>(0.0));
}

// Новое поле смещения для затронутых плиток: старое поле переносится вместе с мазком.
@group(0) @binding(0) var upd_prev: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> upd_tmp: array<vec2<f32>>;
@group(0) @binding(2) var<storage, read> upd_table: array<u32>;
@group(0) @binding(3) var<storage, read> upd_tiles: array<vec2<u32>>;
@group(0) @binding(4) var<uniform> upd_u: U;

fn upd_px(g: vec2<i32>) -> vec2<f32> {
    if (g.x < 0 || g.y < 0 || g.x >= i32(upd_u.cv.x) || g.y >= i32(upd_u.cv.y)) { return vec2<f32>(0.0); }
    let t = vec2<u32>(u32(g.x) / 64u, u32(g.y) / 64u);
    let s = upd_table[t.y * upd_u.cv.z + t.x];
    if (s == 0xffffffffu) { return vec2<f32>(0.0); }
    return textureLoad(upd_prev, disp_xy(upd_u, s, vec2<i32>(i32(u32(g.x) % 64u), i32(u32(g.y) % 64u))), 0).xy;
}

fn upd_at(p: vec2<f32>) -> vec2<f32> {
    let b = floor(p - vec2<f32>(0.5));
    let f = p - vec2<f32>(0.5) - b;
    let x0 = i32(b.x);
    let y0 = i32(b.y);
    let top = mix(upd_px(vec2<i32>(x0, y0)), upd_px(vec2<i32>(x0 + 1, y0)), f.x);
    let bot = mix(upd_px(vec2<i32>(x0, y0 + 1)), upd_px(vec2<i32>(x0 + 1, y0 + 1)), f.x);
    return mix(top, bot, f.y);
}

@compute @workgroup_size(8, 8, 1)
fn update(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let ti = w.x;
    let key = upd_tiles[ti];
    let local = vec2<i32>(i32(l.x + w.y * 8u), i32(l.y + w.z * 8u));
    let g = vec2<i32>(i32(key.x), i32(key.y)) * 64 + local;
    if (g.x < 0 || g.y < 0 || g.x >= i32(upd_u.cv.x) || g.y >= i32(upd_u.cv.y)) { return; }
    let t = vec2<u32>(u32(g.x) / 64u, u32(g.y) / 64u);
    let slot = upd_table[t.y * upd_u.cv.z + t.x];
    if (slot == 0xffffffffu) { return; }
    let d = brush_delta(upd_u, g);
    let current = upd_at(vec2<f32>(g) + vec2<f32>(0.5) + d);
    var next = current + d;
    let limit = max(16.0, upd_u.pr.x * 3.0);
    let len = length(next);
    if (len > limit) { next = next * (limit / len); }
    upd_tmp[ti * 4096u + u32(local.y * 64 + local.x)] = next;
}

// Перенос обновлённых плиток из временного буфера в постоянное поле.
@group(0) @binding(0) var<storage, read> copy_tmp: array<vec2<f32>>;
@group(0) @binding(1) var copy_dst: texture_storage_2d<rg32float, write>;
@group(0) @binding(2) var<storage, read> copy_table: array<u32>;
@group(0) @binding(3) var<storage, read> copy_tiles: array<vec2<u32>>;
@group(0) @binding(4) var<uniform> copy_u: U;
@compute @workgroup_size(8, 8, 1)
fn copy_tile(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let ti = w.x;
    let key = copy_tiles[ti];
    let local = vec2<i32>(i32(l.x + w.y * 8u), i32(l.y + w.z * 8u));
    let s = copy_table[key.y * copy_u.cv.z + key.x];
    if (s == 0xffffffffu) { return; }
    let p = disp_xy(copy_u, s, local);
    let v = copy_tmp[ti * 4096u + u32(local.y * 64 + local.x)];
    textureStore(copy_dst, p, vec4<f32>(v, 0.0, 0.0));
}

// Итог: смещённый исходный слой (для каждой плитки — 64×64 пикселей, упаковано по 8 байт).
@group(0) @binding(0) var atlas: texture_2d<u32>;
@group(0) @binding(1) var<storage, read> lookup: array<u32>;
@group(0) @binding(2) var disp_tex: texture_2d<f32>;
@group(0) @binding(3) var<storage, read> disp_table: array<u32>;
@group(0) @binding(4) var<storage, read> tiles: array<vec2<u32>>;
@group(0) @binding(5) var<storage, read_write> out_px: array<vec2<u32>>;
@group(0) @binding(6) var<uniform> u: U;

fn source_px(g: vec2<i32>) -> vec4<f32> {
    if (g.x < 0 || g.y < 0 || g.x >= i32(u.cv.x) || g.y >= i32(u.cv.y)) { return vec4<f32>(0.0); }
    let t = vec2<u32>(u32(g.x) / 64u, u32(g.y) / 64u);
    let s = lookup[t.y * u.cv.z + t.x];
    if (s == 0xffffffffu) { return vec4<f32>(0.0); }
    let v = textureLoad(atlas, layer_xy(u, s, vec2<i32>(i32(u32(g.x) % 64u), i32(u32(g.y) % 64u))), 0);
    return vec4<f32>(f32(v.x), f32(v.y), f32(v.z), f32(v.w)) * (1.0 / 32768.0);
}

// Бикубический отсчёт (Catmull-Rom), как в C3: 4×4 точек, края — clamp.
fn source_cubic(p: vec2<f32>) -> vec4<f32> {
    let base = floor(p - vec2<f32>(0.5)) + vec2<f32>(0.5);
    let f = p - base;
    let f2 = f * f;
    let f3 = f2 * f;
    let w0 = -0.5 * f3 + f2 - 0.5 * f;
    let w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    let w2 = -1.5 * f3 + 2.0 * f2 + 0.5 * f;
    let w3 = 0.5 * f3 - 0.5 * f2;
    let first = vec2<i32>(i32(base.x - 0.5), i32(base.y - 0.5)) - vec2<i32>(1, 1);
    let maximum = vec2<i32>(i32(u.cv.x), i32(u.cv.y)) - vec2<i32>(1, 1);
    var value = vec4<f32>(0.0);
    for (var oy = 0; oy < 4; oy++) {
        var wy = w3.y;
        if (oy == 0) { wy = w0.y; } else if (oy == 1) { wy = w1.y; } else if (oy == 2) { wy = w2.y; }
        for (var ox = 0; ox < 4; ox++) {
            var wx = w3.x;
            if (ox == 0) { wx = w0.x; } else if (ox == 1) { wx = w1.x; } else if (ox == 2) { wx = w2.x; }
            let q = clamp(first + vec2<i32>(ox, oy), vec2<i32>(0, 0), maximum);
            value += source_px(q) * wx * wy;
        }
    }
    var c = clamp(value, vec4<f32>(0.0), vec4<f32>(1.0));
    c = vec4<f32>(min(c.x, c.w), min(c.y, c.w), min(c.z, c.w), c.w);
    return c;
}

fn disp_px(g: vec2<i32>) -> vec2<f32> {
    if (g.x < 0 || g.y < 0 || g.x >= i32(u.cv.x) || g.y >= i32(u.cv.y)) { return vec2<f32>(0.0); }
    let t = vec2<u32>(u32(g.x) / 64u, u32(g.y) / 64u);
    let s = disp_table[t.y * u.cv.z + t.x];
    if (s == 0xffffffffu) { return vec2<f32>(0.0); }
    return textureLoad(disp_tex, disp_xy(u, s, vec2<i32>(i32(u32(g.x) % 64u), i32(u32(g.y) % 64u))), 0).xy;
}

fn disp_at(p: vec2<f32>) -> vec2<f32> {
    let b = floor(p - vec2<f32>(0.5));
    let f = p - vec2<f32>(0.5) - b;
    let x0 = i32(b.x);
    let y0 = i32(b.y);
    let top = mix(disp_px(vec2<i32>(x0, y0)), disp_px(vec2<i32>(x0 + 1, y0)), f.x);
    let bot = mix(disp_px(vec2<i32>(x0, y0 + 1)), disp_px(vec2<i32>(x0 + 1, y0 + 1)), f.x);
    return mix(top, bot, f.y);
}

@compute @workgroup_size(8, 8, 1)
fn warp(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let ti = w.x;
    let key = tiles[ti];
    let local = vec2<i32>(i32(l.x + w.y * 8u), i32(l.y + w.z * 8u));
    let g = vec2<i32>(i32(key.x), i32(key.y)) * 64 + local;
    let dst = ti * 4096u + u32(local.y * 64 + local.x);
    if (g.x < 0 || g.y < 0 || g.x >= i32(u.cv.x) || g.y >= i32(u.cv.y)) {
        out_px[dst] = vec2<u32>(0u);
        return;
    }
    let d = disp_at(vec2<f32>(g) + vec2<f32>(0.5));
    let p = vec2<f32>(f32(g.x) + 0.5, f32(g.y) + 0.5) + d;
    let c = source_cubic(p);
    let r = u32(round(c.x * 32768.0));
    let gr = u32(round(c.y * 32768.0));
    let b = u32(round(c.z * 32768.0));
    let a = u32(round(c.w * 32768.0));
    out_px[dst] = vec2<u32>(r | (gr << 16u), b | (a << 16u));
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Uni {
    cd: [f32; 4],
    pr: [f32; 4],
    cv: [u32; 4],
    at: [u32; 4],
}

impl Uni {
    fn bytes(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        for v in self.cd { out.extend_from_slice(&v.to_le_bytes()); }
        for v in self.pr { out.extend_from_slice(&v.to_le_bytes()); }
        for v in self.cv { out.extend_from_slice(&v.to_le_bytes()); }
        for v in self.at { out.extend_from_slice(&v.to_le_bytes()); }
        out
    }
}

struct LayerCache {
    path: Vec<usize>,
    uid: u64,
    atlas: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    lookup: wgpu::Buffer,
    slots_row: u32,
    /// Пиксели на момент последней записи истории, только для тронутых плиток.
    /// Ленивый снимок: полный слой (A3 — сотни мегабайт) на старте не копируется.
    baseline: HashMap<Key, Option<Tile<Px>>>,
}

/// Плотная упаковка `count` плиток 64×64 в текстуру в пределах `max_dim`.
/// Возвращает (плиток в ряду, ширина в текселях, высота в текселях).
fn pack_dims(count: u32, max_dim: u32, preferred_row: Option<u32>) -> Option<(u32, u32, u32)> {
    if count == 0 || max_dim < 64 {
        return None;
    }
    let max_rows = max_dim / 64;
    let min_row = count.div_ceil(max_rows).max(1);
    let ideal = (count as f64).sqrt().ceil() as u32;
    let mut row = preferred_row.unwrap_or(ideal).max(min_row).max(1);
    row = row.min(max_rows).min(count);
    if row < min_row {
        return None;
    }
    let rows = count.div_ceil(row);
    if rows > max_rows {
        return None;
    }
    Some((row, row * 64, rows * 64))
}

fn grow_buffer(slot: &mut Option<(wgpu::Buffer, u64)>, device: &wgpu::Device, need: u64, usage: wgpu::BufferUsages, label: &str) -> bool {
    if slot.as_ref().is_some_and(|(_, cap)| *cap >= need) {
        return true;
    }
    let cap = need.max(4096).next_power_of_two();
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: cap,
        usage,
        mapped_at_creation: false,
    });
    *slot = Some((buffer, cap));
    true
}

fn buffer_slice(buffer: &wgpu::Buffer, offset: u64, size: u64) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
        buffer,
        offset,
        size: NonZeroU64::new(size),
    })
}

fn tile_from_bytes(bytes: &[u8]) -> Tile<Px> {
    debug_assert_eq!(bytes.len(), TILE_BYTES);
    let mut px: Vec<[u16; 4]> = Vec::with_capacity(TILE_LEN);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), px.as_mut_ptr() as *mut u8, TILE_BYTES);
        px.set_len(TILE_LEN);
    }
    Tile(px.into_boxed_slice())
}

/// Изменения тронутых плиток от `baseline` к `current`; после вызова `baseline` становится
/// равен `current` для этих плиток, поэтому следующий вызов даст только следующий шаг.
fn take_layer_changes(baseline: &mut HashMap<Key, Option<Tile<Px>>>, current: &ColorMap) -> Vec<(Key, Option<Tile<Px>>)> {
    let mut keys: Vec<Key> = baseline.keys().copied().collect();
    keys.sort_unstable();
    let mut tiles = Vec::new();
    for key in keys {
        let now = current.tiles.get(&key);
        let Some(old) = baseline.get(&key) else { continue };
        if old.as_ref() != now {
            let before = old.clone();
            baseline.insert(key, now.cloned());
            tiles.push((key, before));
        }
    }
    tiles
}

fn restore_layer_changes(baseline: &HashMap<Key, Option<Tile<Px>>>, current: &mut ColorMap) -> Vec<Key> {
    let mut keys: Vec<Key> = baseline.keys().copied().collect();
    keys.sort_unstable();
    for key in &keys {
        match baseline.get(key).cloned().flatten() {
            Some(tile) => {
                current.tiles.insert(*key, tile);
            }
            None => {
                current.tiles.remove(key);
            }
        }
    }
    keys
}

pub struct Session {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    disp_slots_row: u32,
    grid: [u32; 2],
    canvas: [u32; 2],
    layers: Vec<LayerCache>,
    /// Плитки, показанные во время текущего мазка прямо с видеокарты (без чтения на
    /// процессор); на отпускании кисти пересчитываются и переносятся в документ одним разом.
    live_touched: HashSet<Key>,
    disp: wgpu::Texture,
    disp_view: wgpu::TextureView,
    disp_table: wgpu::Buffer,
    disp_map: HashMap<Key, u32>,
    disp_slots: u32,
    disp_cap: u32,
    clear_pipeline: wgpu::ComputePipeline,
    clear_layout: wgpu::BindGroupLayout,
    clear_uniform: wgpu::Buffer,
    update_pipeline: wgpu::ComputePipeline,
    update_layout: wgpu::BindGroupLayout,
    copy_pipeline: wgpu::ComputePipeline,
    copy_layout: wgpu::BindGroupLayout,
    warp_pipeline: wgpu::ComputePipeline,
    warp_layout: wgpu::BindGroupLayout,
    tile_buf: Option<(wgpu::Buffer, u64)>,
    tmp_field: Option<(wgpu::Buffer, u64)>,
    out_buf: Option<(wgpu::Buffer, u64)>,
    read_buf: Option<(wgpu::Buffer, u64)>,
    pub mark: u64,
    pub changed: bool,
    pub selected: Vec<usize>,
    pub target: u8,
    /// 0 — перемещение, 1 — расширение, 2 — сжатие.
    pub mode: u8,
    pub tab: usize,
}

fn storage(read_only: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None }
}

fn bind_entry(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None }
}

fn pipeline(device: &wgpu::Device, module: &wgpu::ShaderModule, layout: &wgpu::BindGroupLayout, entry: &str) -> wgpu::ComputePipeline {
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("gpu_liquify"), bind_group_layouts: &[layout], push_constant_ranges: &[] });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some("gpu_liquify"), layout: Some(&pl), module, entry_point: entry, compilation_options: Default::default(), cache: None })
}

fn texture(device: &wgpu::Device, width: u32, height: u32, format: wgpu::TextureFormat, usage: wgpu::TextureUsages, label: &str) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

impl Session {
    /// `paths` — пути обычных слоёв, которые деформирует пластика.
    pub fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>, doc: &Document, paths: Vec<Vec<usize>>, selected: Vec<usize>, target: u8, tab: usize) -> Result<Self, String> {
        device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let result = Self::build(device.clone(), queue, doc, paths, selected, target, tab);
        let (e1, e2) = (pollster::block_on(device.pop_error_scope()), pollster::block_on(device.pop_error_scope()));
        if let Some(e) = e2.iter().chain(&e1).next() {
            return Err(format!("Пластика недоступна: {e}"));
        }
        result
    }

    fn build(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>, doc: &Document, paths: Vec<Vec<usize>>, selected: Vec<usize>, target: u8, tab: usize) -> Result<Self, String> {
        if doc.width == 0 || doc.height == 0 {
            return Err("Нет пикселей для пластики".into());
        }
        let grid = [doc.width.div_ceil(TILE as u32), doc.height.div_ceil(TILE as u32)];
        let grid_tiles = grid[0] * grid[1];
        let max_dim = device.limits().max_texture_dimension_2d;
        let max_slots = (max_dim / 64) * (max_dim / 64);
        if max_slots == 0 || grid_tiles > max_slots {
            return Err("Холст слишком велик для пластики на этой видеокарте".into());
        }

        let mut layers = Vec::with_capacity(paths.len());
        let mut disp_map: HashMap<Key, u32> = HashMap::new();
        for path in paths {
            let Some(layer) = doc.layer(&path) else { continue };
            let valid: Vec<(Key, &Tile<Px>)> = layer
                .pixels
                .tiles
                .iter()
                .filter(|(k, _)| k.0 >= 0 && k.1 >= 0 && (k.0 as u32) < grid[0] && (k.1 as u32) < grid[1])
                .map(|(k, t)| (*k, t))
                .collect();
            if valid.is_empty() {
                continue;
            }
            let Some((slots_row, width, height)) = pack_dims(valid.len() as u32, max_dim, None) else {
                return Err("Слишком много плиток для пластики".into());
            };
            let atlas = texture(&device, width, height, wgpu::TextureFormat::Rgba16Uint, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, "liquify_atlas");
            let atlas_view = atlas.create_view(&Default::default());
            let mut lookup = vec![u32::MAX; grid_tiles as usize];
            for (i, (key, tile)) in valid.iter().enumerate() {
                let s = i as u32;
                lookup[(key.1 as u32 * grid[0] + key.0 as u32) as usize] = s;
                if !disp_map.contains_key(key) && (disp_map.len() as u32) < max_slots {
                    disp_map.insert(*key, disp_map.len() as u32);
                }
                let origin = wgpu::Origin3d { x: (s % slots_row) * 64, y: (s / slots_row) * 64, z: 0 };
                let bytes = unsafe { std::slice::from_raw_parts(tile.0.as_ptr() as *const u8, TILE_BYTES) };
                queue.write_texture(
                    wgpu::ImageCopyTexture { texture: &atlas, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                    bytes,
                    wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(64 * 8), rows_per_image: None },
                    wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                );
            }
            let lookup = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("liquify_lookup"),
                contents: &lookup.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
                usage: wgpu::BufferUsages::STORAGE,
            });
            layers.push(LayerCache { path, uid: layer.uid, atlas, atlas_view, lookup, slots_row, baseline: HashMap::new() });
        }
        if layers.is_empty() {
            return Err("Нет пикселей для пластики".into());
        }

        // Поле смещения: на все плитки холста, плотно упаковано (без квадратной
        // степени двойки на пол-гигабайта).
        let disp_cap = grid_tiles;
        let Some((disp_slots_row, disp_w, disp_h)) = pack_dims(disp_cap, max_dim, Some(grid[0])) else {
            return Err("Холст слишком велик для пластики на этой видеокарте".into());
        };
        let disp = texture(&device, disp_w, disp_h, wgpu::TextureFormat::Rg32Float, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING, "liquify_disp");
        let disp_view = disp.create_view(&Default::default());

        let mut table = vec![u32::MAX; grid_tiles as usize];
        for (key, s) in &disp_map {
            table[(key.1 as u32 * grid[0] + key.0 as u32) as usize] = *s;
        }
        let disp_table = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("liquify_disp_table"),
            contents: &table.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });
        let disp_slots = disp_map.len() as u32;

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("gpu_liquify"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let t2f = |binding| bind_entry(binding, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false });
        let t2u = |binding| bind_entry(binding, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Uint, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false });
        let st = |binding| bind_entry(binding, wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format: wgpu::TextureFormat::Rg32Float, view_dimension: wgpu::TextureViewDimension::D2 });
        let uni = |binding| bind_entry(binding, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None });

        let clear_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("liquify_clear"), entries: &[st(0), uni(1)] });
        let update_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("liquify_update"), entries: &[t2f(0), bind_entry(1, storage(false)), bind_entry(2, storage(true)), bind_entry(3, storage(true)), uni(4)] });
        let copy_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("liquify_copy"), entries: &[bind_entry(0, storage(true)), st(1), bind_entry(2, storage(true)), bind_entry(3, storage(true)), uni(4)] });
        let warp_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("liquify_warp"),
            entries: &[t2u(0), bind_entry(1, storage(true)), t2f(2), bind_entry(3, storage(true)), bind_entry(4, storage(true)), bind_entry(5, storage(false)), uni(6)],
        });

        let clear_pipeline = pipeline(&device, &module, &clear_layout, "clear");
        let update_pipeline = pipeline(&device, &module, &update_layout, "update");
        let copy_pipeline = pipeline(&device, &module, &copy_layout, "copy_tile");
        let warp_pipeline = pipeline(&device, &module, &warp_layout, "warp");

        let clear_uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("liquify_clear_u"),
            contents: &[disp_w, disp_h, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        let session = Self {
            device, queue, disp_slots_row, grid, canvas: [doc.width, doc.height], layers, live_touched: HashSet::new(), disp, disp_view, disp_table, disp_map, disp_slots, disp_cap,
            clear_pipeline, clear_layout, clear_uniform, update_pipeline, update_layout, copy_pipeline, copy_layout, warp_pipeline, warp_layout,
            tile_buf: None, tmp_field: None, out_buf: None, read_buf: None,
            mark: doc.history_mark(), changed: false, selected, target, mode: 0, tab,
        };
        session.clear_disp();
        Ok(session)
    }

    fn clear_disp(&self) {
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("liquify_clear"),
            layout: &self.clear_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.disp_view) }, wgpu::BindGroupEntry { binding: 1, resource: self.clear_uniform.as_entire_binding() }],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.clear_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(self.disp.width().div_ceil(8), self.disp.height().div_ceil(8), 1);
        }
        self.queue.submit(Some(enc.finish()));
    }

    fn ensure_disp(&mut self, keys: &[Key]) -> Result<(), String> {
        for key in keys {
            if self.disp_map.contains_key(key) {
                continue;
            }
            if self.disp_slots >= self.disp_cap {
                return Err("Поле смещения переполнено: слишком много плиток".into());
            }
            let s = self.disp_slots;
            self.disp_slots += 1;
            self.disp_map.insert(*key, s);
            let index = (key.1 as u32 * self.grid[0] + key.0 as u32) as usize;
            self.queue.write_buffer(&self.disp_table, (index * 4) as u64, &s.to_le_bytes());
        }
        Ok(())
    }

    fn uni(&self, center: [f32; 2], delta: [f32; 2], radius: f32, hardness: f32, strength: f32, mode: u8, layer_slots_row: u32) -> Uni {
        Uni {
            cd: [center[0], center[1], delta[0], delta[1]],
            pr: [radius, radius * hardness.clamp(0.0, 1.0), strength.clamp(0.0, 1.0), mode as f32],
            cv: [self.canvas[0], self.canvas[1], self.grid[0], self.grid[1]],
            at: [0, layer_slots_row, 0, self.disp_slots_row],
        }
    }

    fn uniform(&self, u: Uni) -> wgpu::Buffer {
        self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("liquify_u"), contents: &u.bytes(), usage: wgpu::BufferUsages::UNIFORM })
    }

    /// Плитки, которых касается круг кисти в этот шаг.
    fn step_tiles(&self, center: [f32; 2], delta: [f32; 2], radius: f32) -> Vec<Key> {
        // Плитки, которых круг кисти не касается, не меняют поле смещения (d = 0),
        // поэтому их можно не обновлять и не перерисовывать. Запас 1 px страхует
        // границу круга от разницы округления.
        let padding = radius + (delta[0] * delta[0] + delta[1] * delta[1]).sqrt() + 3.0;
        let x0 = ((center[0] - padding).floor() as i32).div_euclid(TILE).max(0);
        let y0 = ((center[1] - padding).floor() as i32).div_euclid(TILE).max(0);
        let x1 = ((center[0] + padding).ceil() as i32).div_euclid(TILE).min(self.grid[0] as i32 - 1);
        let y1 = ((center[1] + padding).ceil() as i32).div_euclid(TILE).min(self.grid[1] as i32 - 1);
        if x0 > x1 || y0 > y1 {
            return Vec::new();
        }
        let reach = radius + 1.0;
        let reach2 = reach * reach;
        let mut tiles: Vec<Key> = Vec::new();
        for ty in y0..=y1 {
            let py0 = ty as f32 * 64.0 + 0.5;
            let py1 = py0 + 63.0;
            let dy = if center[1] < py0 { py0 - center[1] } else if center[1] > py1 { center[1] - py1 } else { 0.0 };
            for tx in x0..=x1 {
                let px0 = tx as f32 * 64.0 + 0.5;
                let px1 = px0 + 63.0;
                let dx = if center[0] < px0 { px0 - center[0] } else if center[0] > px1 { center[0] - px1 } else { 0.0 };
                if dx * dx + dy * dy <= reach2 {
                    tiles.push((tx, ty));
                }
            }
        }
        tiles
    }

    /// Обновить поле смещения для одного шага (без чтения результата на процессор).
    fn update_field(&mut self, tiles: &[Key], center: [f32; 2], delta: [f32; 2], radius: f32, hardness: f32, strength: f32, mode: u8) -> Result<(), String> {
        self.ensure_disp(tiles)?;
        let list_bytes = tiles.len() as u64 * 8;
        if !grow_buffer(&mut self.tile_buf, &self.device, list_bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "liquify_tiles") {
            return Err("Слишком много плиток для пластики".into());
        }
        let tile_data: Vec<u8> = tiles.iter().flat_map(|k| [k.0 as u32, k.1 as u32]).flat_map(|v| v.to_le_bytes()).collect();
        self.queue.write_buffer(&self.tile_buf.as_ref().unwrap().0, 0, &tile_data);

        let field_bytes = tiles.len() as u64 * TILE_LEN as u64 * 8;
        let limits = self.device.limits();
        if field_bytes > limits.max_storage_buffer_binding_size as u64 || field_bytes > limits.max_buffer_size {
            return Err("Слишком много плиток для пластики".into());
        }
        if !grow_buffer(&mut self.tmp_field, &self.device, field_bytes, wgpu::BufferUsages::STORAGE, "liquify_field_tmp") {
            return Err("Слишком много плиток для пластики".into());
        }

        let list = &self.tile_buf.as_ref().unwrap().0;
        let tmp = &self.tmp_field.as_ref().unwrap().0;
        let u = self.uniform(self.uni(center, delta, radius, hardness, strength, mode, 0));
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("liquify_update"),
            layout: &self.update_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.disp_view) },
                wgpu::BindGroupEntry { binding: 1, resource: buffer_slice(tmp, 0, field_bytes) },
                wgpu::BindGroupEntry { binding: 2, resource: self.disp_table.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: buffer_slice(list, 0, list_bytes) },
                wgpu::BindGroupEntry { binding: 4, resource: u.as_entire_binding() },
            ],
        });
        let copy_u = self.uniform(self.uni(center, delta, radius, hardness, strength, mode, 0));
        let copy_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("liquify_copy"),
            layout: &self.copy_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buffer_slice(tmp, 0, field_bytes) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.disp_view) },
                wgpu::BindGroupEntry { binding: 2, resource: self.disp_table.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: buffer_slice(list, 0, list_bytes) },
                wgpu::BindGroupEntry { binding: 4, resource: copy_u.as_entire_binding() },
            ],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.update_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(tiles.len() as u32, 8, 8);
        }
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.copy_pipeline);
            pass.set_bind_group(0, &copy_bg, &[]);
            pass.dispatch_workgroups(tiles.len() as u32, 8, 8);
        }
        self.queue.submit(Some(enc.finish()));
        Ok(())
    }

    /// Несколько шагов пластики за один кадр: поле смещения обновляется на GPU для каждого
    /// шага, а искажённые плитки пересчитываются и читаются на процессор один раз — по
    /// объединению затронутых плиток (искажение всегда берётся из исходного слоя и итогового поля).
    pub fn steps(&mut self, doc: &mut Document, points: &[([f32; 2], [f32; 2])], radius: f32, hardness: f32, strength: f32, mode: u8) -> Result<Vec<(Vec<usize>, Vec<Key>)>, String> {
        let mut union: Vec<Key> = Vec::new();
        for &(center, delta) in points {
            let tiles = self.step_tiles(center, delta, radius);
            if tiles.is_empty() {
                continue;
            }
            self.update_field(&tiles, center, delta, radius, hardness, strength, mode)?;
            union.extend_from_slice(&tiles);
        }
        if union.is_empty() {
            return Ok(Vec::new());
        }
        union.sort_unstable();
        union.dedup();
        let list_bytes = union.len() as u64 * 8;
        if !grow_buffer(&mut self.tile_buf, &self.device, list_bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "liquify_tiles") {
            return Err("Слишком много плиток для пластики".into());
        }
        let tile_data: Vec<u8> = union.iter().flat_map(|k| [k.0 as u32, k.1 as u32]).flat_map(|v| v.to_le_bytes()).collect();
        self.queue.write_buffer(&self.tile_buf.as_ref().unwrap().0, 0, &tile_data);
        let last = points.last().copied().unwrap_or(([0.0, 0.0], [0.0, 0.0]));
        self.warp_layers(doc, &union, last.0, last.1, radius, hardness, strength, mode)
    }

    /// Один шаг пластики: сдвиг поля и пересчёт плиток вокруг кисти.
    pub fn step(&mut self, doc: &mut Document, center: [f32; 2], delta: [f32; 2], radius: f32, hardness: f32, strength: f32, mode: u8) -> Result<Vec<(Vec<usize>, Vec<Key>)>, String> {
        self.steps(doc, &[(center, delta)], radius, hardness, strength, mode)
    }

    /// Шаги пластики для показа силами видеокарты: поле смещения обновляется на GPU, а
    /// искажённые плитки пишутся прямо в атлас GPU-показа (без чтения на процессор и без
    /// обратной загрузки). Документ при этом не меняется — пиксели переносятся в него на
    /// отпускании кисти одним чтением (`finish_live`).
    pub fn steps_live(&mut self, points: &[([f32; 2], [f32; 2])], radius: f32, hardness: f32, strength: f32, mode: u8) -> Result<Vec<(Vec<usize>, Vec<Key>)>, String> {
        let mut union: Vec<Key> = Vec::new();
        for &(center, delta) in points {
            let tiles = self.step_tiles(center, delta, radius);
            if tiles.is_empty() {
                continue;
            }
            self.update_field(&tiles, center, delta, radius, hardness, strength, mode)?;
            union.extend_from_slice(&tiles);
        }
        if union.is_empty() {
            return Ok(Vec::new());
        }
        union.sort_unstable();
        union.dedup();
        let list_bytes = union.len() as u64 * 8;
        if !grow_buffer(&mut self.tile_buf, &self.device, list_bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "liquify_tiles") {
            return Err("Слишком много плиток для пластики".into());
        }
        let tile_data: Vec<u8> = union.iter().flat_map(|k| [k.0 as u32, k.1 as u32]).flat_map(|v| v.to_le_bytes()).collect();
        self.queue.write_buffer(&self.tile_buf.as_ref().unwrap().0, 0, &tile_data);
        let last = points.last().copied().unwrap_or(([0.0, 0.0], [0.0, 0.0]));
        let _ = (last.0, last.1);
        self.warp_to_gpu_live(&union)
    }

    fn warp_to_gpu_live(&mut self, tiles: &[Key]) -> Result<Vec<(Vec<usize>, Vec<Key>)>, String> {
        let layer_count = self.layers.len();
        let layer_bytes = tiles.len() as u64 * TILE_BYTES as u64;
        let total_bytes = layer_bytes * layer_count as u64;
        let list_bytes = tiles.len() as u64 * 8;
        let limits = self.device.limits();
        if layer_bytes > limits.max_storage_buffer_binding_size as u64 || total_bytes > limits.max_buffer_size {
            return Err("Слишком много плиток для пластики".into());
        }
        if !grow_buffer(&mut self.out_buf, &self.device, total_bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, "liquify_out") {
            return Err("Слишком много плиток для пластики".into());
        }
        let mut targets = Vec::with_capacity(layer_count);
        for layer in &self.layers {
            let Some(entry) = crate::gpu_live::reserve_live_slots(layer.uid, tiles) else {
                return Err("GPU-показ недоступен для пластики".into());
            };
            targets.push(entry);
        }
        let out = &self.out_buf.as_ref().unwrap().0;
        let list = &self.tile_buf.as_ref().unwrap().0;
        let mut enc = self.device.create_command_encoder(&Default::default());
        for li in 0..layer_count {
            let layer = &self.layers[li];
            let u = self.uniform(self.uni([0.0, 0.0], [0.0, 0.0], 1.0, 0.5, 0.8, 0, layer.slots_row));
            let out_slice = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: out,
                offset: li as u64 * layer_bytes,
                size: NonZeroU64::new(layer_bytes),
            });
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("liquify_warp_live"),
                layout: &self.warp_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&layer.atlas_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: layer.lookup.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.disp_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: self.disp_table.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: buffer_slice(list, 0, list_bytes) },
                    wgpu::BindGroupEntry { binding: 5, resource: out_slice },
                    wgpu::BindGroupEntry { binding: 6, resource: u.as_entire_binding() },
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.warp_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(tiles.len() as u32, 8, 8);
        }
        for (li, (atlas, slots)) in targets.iter().enumerate() {
            for (ti, &slot) in slots.iter().enumerate() {
                let offset = (li as u64 * tiles.len() as u64 + ti as u64) * TILE_BYTES as u64;
                let origin = wgpu::Origin3d { x: (slot % 64) * 64, y: ((slot / 64) % 64) * 64, z: slot / 4096 };
                enc.copy_buffer_to_texture(
                    wgpu::ImageCopyBuffer {
                        buffer: out,
                        layout: wgpu::ImageDataLayout { offset, bytes_per_row: Some(64 * 8), rows_per_image: Some(64) },
                    },
                    wgpu::ImageCopyTexture { texture: &atlas.texture, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                    wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                );
            }
        }
        self.queue.submit(Some(enc.finish()));
        self.live_touched.extend(tiles.iter().copied());
        self.changed = true;
        let mut changed = Vec::with_capacity(layer_count);
        for layer in &self.layers {
            changed.push((layer.path.clone(), tiles.to_vec()));
        }
        Ok(changed)
    }

    /// Прогрев конвейера `warp`: первая отправка компилирует шейдер на драйвере (на Windows
    /// это десятки мс). Делаем одну холостую диспетчеризацию заранее, при включении инструмента,
    /// чтобы первый кадр мазка не подвисал. Результат никуда не копируется.
    pub fn warmup(&mut self) {
        let Some(layer) = self.layers.first() else { return };
        let layer_bytes = TILE_BYTES as u64;
        let total_bytes = layer_bytes * self.layers.len() as u64;
        if !grow_buffer(&mut self.out_buf, &self.device, total_bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, "liquify_out") {
            return;
        }
        if !grow_buffer(&mut self.tile_buf, &self.device, 8, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "liquify_tiles") {
            return;
        }
        self.queue.write_buffer(&self.tile_buf.as_ref().unwrap().0, 0, &[0u8; 8]);
        let out = &self.out_buf.as_ref().unwrap().0;
        let list = &self.tile_buf.as_ref().unwrap().0;
        let u = self.uniform(self.uni([0.0, 0.0], [0.0, 0.0], 1.0, 0.5, 0.8, 0, layer.slots_row));
        let out_slice = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: out,
            offset: 0,
            size: NonZeroU64::new(layer_bytes),
        });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("liquify_warp_warmup"),
            layout: &self.warp_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&layer.atlas_view) },
                wgpu::BindGroupEntry { binding: 1, resource: layer.lookup.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.disp_view) },
                wgpu::BindGroupEntry { binding: 3, resource: self.disp_table.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: buffer_slice(list, 0, 8) },
                wgpu::BindGroupEntry { binding: 5, resource: out_slice },
                wgpu::BindGroupEntry { binding: 6, resource: u.as_entire_binding() },
            ],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.warp_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(1, 8, 8);
        }
        self.queue.submit(Some(enc.finish()));
    }

    pub fn live_pending(&self) -> bool {
        !self.live_touched.is_empty()
    }

    /// Конец мазка: пересчитать все тронутые за мазок плитки по итоговому полю и один раз
    /// прочитать их на процессор (обновляет документ и ленивый снимок истории).
    pub fn finish_live(&mut self, doc: &mut Document) -> Result<Vec<(Vec<usize>, Vec<Key>)>, String> {
        if self.live_touched.is_empty() {
            return Ok(Vec::new());
        }
        let mut tiles: Vec<Key> = self.live_touched.iter().copied().collect();
        tiles.sort_unstable();
        let list_bytes = tiles.len() as u64 * 8;
        if !grow_buffer(&mut self.tile_buf, &self.device, list_bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "liquify_tiles") {
            return Err("Слишком много плиток для пластики".into());
        }
        let tile_data: Vec<u8> = tiles.iter().flat_map(|k| [k.0 as u32, k.1 as u32]).flat_map(|v| v.to_le_bytes()).collect();
        self.queue.write_buffer(&self.tile_buf.as_ref().unwrap().0, 0, &tile_data);
        let res = self.warp_layers(doc, &tiles, [0.0, 0.0], [0.0, 0.0], 1.0, 0.5, 0.8, 0);
        if res.is_ok() {
            self.live_touched.clear();
        }
        res
    }

    fn warp_layers(&mut self, doc: &mut Document, tiles: &[Key], center: [f32; 2], delta: [f32; 2], radius: f32, hardness: f32, strength: f32, mode: u8) -> Result<Vec<(Vec<usize>, Vec<Key>)>, String> {
        let layer_count = self.layers.len();
        let layer_bytes = tiles.len() as u64 * TILE_BYTES as u64;
        let total_bytes = layer_bytes * layer_count as u64;
        let list_bytes = tiles.len() as u64 * 8;
        let limits = self.device.limits();
        if layer_bytes > limits.max_storage_buffer_binding_size as u64 || total_bytes > limits.max_buffer_size {
            return Err("Слишком много плиток для пластики".into());
        }
        if !grow_buffer(&mut self.out_buf, &self.device, total_bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, "liquify_out") {
            return Err("Слишком много плиток для пластики".into());
        }
        if !grow_buffer(&mut self.read_buf, &self.device, total_bytes, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, "liquify_read") {
            return Err("Слишком много плиток для пластики".into());
        }
        let out = &self.out_buf.as_ref().unwrap().0;
        let read = &self.read_buf.as_ref().unwrap().0;
        let list = &self.tile_buf.as_ref().unwrap().0;

        let mut enc = self.device.create_command_encoder(&Default::default());
        for li in 0..layer_count {
            let layer = &self.layers[li];
            let u = self.uniform(self.uni(center, delta, radius, hardness, strength, mode, layer.slots_row));
            let out_slice = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: out,
                offset: li as u64 * layer_bytes,
                size: NonZeroU64::new(layer_bytes),
            });
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("liquify_warp"),
                layout: &self.warp_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&layer.atlas_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: layer.lookup.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.disp_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: self.disp_table.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: buffer_slice(list, 0, list_bytes) },
                    wgpu::BindGroupEntry { binding: 5, resource: out_slice },
                    wgpu::BindGroupEntry { binding: 6, resource: u.as_entire_binding() },
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.warp_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(tiles.len() as u32, 8, 8);
        }
        enc.copy_buffer_to_buffer(out, 0, read, 0, total_bytes);
        self.queue.submit(Some(enc.finish()));

        let slice = read.slice(0..total_bytes);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r.is_ok()); });
        self.device.poll(wgpu::Maintain::Wait);
        if !rx.recv().unwrap_or(false) {
            read.unmap();
            return Err("Не удалось прочитать результат пластики".into());
        }
        let mut changed = Vec::new();
        {
            let data = slice.get_mapped_range();
            for li in 0..layer_count {
                let path = self.layers[li].path.clone();
                let Some(target) = doc.layer_mut(&path) else { continue };
                let layer = &mut self.layers[li];
                let base_off = li as u64 * layer_bytes;
                // Разбор и проверка пустоты плиток параллельно: на 1000-пиксельной кисти
                // это сотни плиток за шаг, и однопоточная копия 32 КБ на плитку заметна.
                let data: &[u8] = &data;
                let converted: Vec<(bool, Tile<Px>)> = paint_core::par::collect(tiles.len(), |ti| {
                    let off = (base_off + ti as u64 * TILE_BYTES as u64) as usize;
                    let bytes = &data[off..off + TILE_BYTES];
                    let tile = tile_from_bytes(bytes);
                    let is_empty = tile.0.iter().all(|p| *p == [0; 4]);
                    (is_empty, tile)
                });
                let mut keys = Vec::with_capacity(tiles.len());
                for (key, (is_empty, tile)) in tiles.iter().zip(converted.into_iter()) {
                    if !layer.baseline.contains_key(key) {
                        let prev = target.pixels.tiles.get(key).cloned();
                        layer.baseline.insert(*key, prev);
                    }
                    if is_empty {
                        target.pixels.tiles.remove(key);
                    } else {
                        target.pixels.tiles.insert(*key, tile);
                    }
                    keys.push(*key);
                }
                if !keys.is_empty() {
                    changed.push((path, keys));
                }
            }
        }
        read.unmap();
        self.changed = true;
        Ok(changed)
    }

    /// Изменения с прошлой записи истории и сдвиг этой границы на текущие пиксели. Так каждый
    /// мазок пластики становится отдельным шагом, а поле смещения на видеокарте остаётся
    /// непрерывным и не сбрасывается между мазками.
    pub fn take_changes(&mut self, doc: &Document) -> Vec<(Vec<usize>, Vec<(Key, Option<Tile<Px>>)>)> {
        let mut out = Vec::new();
        for layer in &mut self.layers {
            let Some(current) = doc.layer(&layer.path) else { continue };
            let tiles = take_layer_changes(&mut layer.baseline, &current.pixels);
            if !tiles.is_empty() {
                out.push((layer.path.clone(), tiles));
            }
        }
        out
    }

    /// Отмена текущего (ещё не записанного) мазка: вернуть пиксели последней записи истории,
    /// уже записанные мазки остаются. Сессия после этого сбрасывается вызывающим кодом.
    pub fn restore(&self, doc: &mut Document) -> Vec<Key> {
        let mut keys = Vec::new();
        for layer in &self.layers {
            if let Some(target) = doc.layer_mut(&layer.path) {
                keys.extend(restore_layer_changes(&layer.baseline, &mut target.pixels));
            }
        }
        keys.sort_unstable();
        keys.dedup();
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(value: u16) -> Tile<Px> {
        Tile(vec![[value, value, value, value]; TILE_LEN].into_boxed_slice())
    }

    #[test]
    fn each_liquify_stroke_is_a_separate_history_step() {
        let key = (0, 0);
        let mut baseline = HashMap::new();
        baseline.insert(key, Some(tile(1)));

        let mut first = ColorMap::new();
        first.tiles.insert(key, tile(2));
        let changes = take_layer_changes(&mut baseline, &first);
        assert_eq!(changes, vec![(key, Some(tile(1)))]);
        assert_eq!(baseline.get(&key), Some(&Some(tile(2))));

        // второй мазок: в истории должен быть именно снимок после первого, а не исходный
        let mut second = ColorMap::new();
        second.tiles.insert(key, tile(3));
        let changes = take_layer_changes(&mut baseline, &second);
        assert_eq!(changes, vec![(key, Some(tile(2)))]);
        assert_eq!(baseline.get(&key), Some(&Some(tile(3))));

        // без изменений — пустой шаг
        assert!(take_layer_changes(&mut baseline, &second).is_empty());
    }

    #[test]
    fn liquify_history_sees_new_and_removed_tiles() {
        let mut baseline = HashMap::new();
        baseline.insert((0, 0), Some(tile(1)));
        baseline.insert((1, 0), None);

        // плитка появилась
        let mut with_new = ColorMap::new();
        with_new.tiles.insert((0, 0), tile(1));
        with_new.tiles.insert((1, 0), tile(7));
        let changes = take_layer_changes(&mut baseline, &with_new);
        assert_eq!(changes, vec![((1, 0), None)]);
        assert_eq!(baseline.get(&(1, 0)), Some(&Some(tile(7))));

        // плитка исчезла
        let empty = ColorMap::new();
        let changes = take_layer_changes(&mut baseline, &empty);
        let mut keys: Vec<Key> = changes.iter().map(|(key, _)| *key).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec![(0, 0), (1, 0)]);
        assert_eq!(changes.iter().find(|(key, _)| *key == (1, 0)).unwrap().1, Some(tile(7)));
        assert_eq!(baseline.get(&(0, 0)), Some(&None));
    }

    #[test]
    fn liquify_restore_returns_only_touched_tiles() {
        let mut baseline = HashMap::new();
        baseline.insert((0, 0), Some(tile(1)));
        baseline.insert((1, 0), None);
        let mut current = ColorMap::new();
        current.tiles.insert((0, 0), tile(9));
        current.tiles.insert((1, 0), tile(7));
        let keys = restore_layer_changes(&baseline, &mut current);
        assert_eq!(keys, vec![(0, 0), (1, 0)]);
        assert_eq!(current.tiles.get(&(0, 0)), Some(&tile(1)));
        assert!(!current.tiles.contains_key(&(1, 0)));
    }

    #[test]
    fn pack_dims_supports_a3_and_respects_texture_limit() {
        let a3_tiles = 3508u32.div_ceil(64) * 4961u32.div_ceil(64);
        assert_eq!(a3_tiles, 4290);
        assert!(pack_dims(a3_tiles, 8192, None).is_some());
        assert!(pack_dims(a3_tiles, 8192, Some(55)).is_some());
        assert!(pack_dims(a3_tiles, 4096, None).is_none());
        let (row, w, h) = pack_dims(1, 8192, None).unwrap();
        assert_eq!((row, w, h), (1, 64, 64));
        let (row, w, h) = pack_dims(a3_tiles, 8192, Some(55)).unwrap();
        assert_eq!((row, w, h), (55, 3520, 4992));
    }

    fn step_probe_device() -> Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>)> {
        let backends = wgpu::util::backend_bits_from_env().unwrap_or(wgpu::Backends::PRIMARY);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends, ..Default::default() });
        let adapter = instance.enumerate_adapters(backends).into_iter().next()?;
        let (d, q) = pollster::block_on(adapter.request_device(&Default::default(), None)).ok()?;
        Some((Arc::new(d), Arc::new(q)))
    }

    fn step_probe_fill(doc: &mut Document, li: usize, seed: u32) {
        let gx = doc.width.div_ceil(64);
        let gy = doc.height.div_ceil(64);
        for ty in 0..gy {
            for tx in 0..gx {
                let mut px = Vec::with_capacity(TILE_LEN);
                for ly in 0..64 {
                    for lx in 0..64 {
                        let x = tx * 64 + lx;
                        let y = ty * 64 + ly;
                        px.push([
                            ((x * 37 + y * 11 + seed * 97) % 30000 + 1000) as u16,
                            ((x * 13 + y * 29 + seed * 53) % 30000 + 1000) as u16,
                            ((x * 7 + y * 17 + seed * 31) % 30000 + 1000) as u16,
                            32768,
                        ]);
                    }
                }
                doc.layers[li].pixels.tiles.insert((tx as i32, ty as i32), Tile(px.into_boxed_slice()));
            }
        }
    }

    fn step_probe_hash(doc: &Document) -> (u64, usize) {
        let mut h = 0xcbf29ce484222325u64;
        let mut n = 0usize;
        for layer in &doc.layers {
            let mut keys: Vec<Key> = layer.pixels.tiles.keys().copied().collect();
            keys.sort_unstable();
            for k in keys {
                let t = &layer.pixels.tiles[&k];
                n += 1;
                for v in t.0.iter().flat_map(|p| p.iter()) {
                    h ^= *v as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
            }
        }
        (h, n)
    }

    #[test]
    #[ignore]
    fn liquify_golden_probe() {
        let Some((device, queue)) = step_probe_device() else { eprintln!("skip: no gpu"); return };
        let mut doc = Document::new(512, 384);
        doc.add_layer("Layer 2");
        step_probe_fill(&mut doc, 0, 1);
        step_probe_fill(&mut doc, 1, 2);
        let before = step_probe_hash(&doc);
        let mut session = Session::new(device, queue, &doc, vec![vec![0], vec![1]], vec![0], 0, 0).unwrap();
        for (c, d, r, hard, strength, mode) in [
            ([150.0, 120.0], [18.0, -12.0], 80.0, 0.5, 0.8, 0u8),
            ([180.0, 130.0], [10.0, 6.0], 60.0, 1.0, 1.0, 1u8),
            ([220.0, 160.0], [-8.0, 8.0], 50.0, 0.2, 0.6, 2u8),
        ] {
            let changed = session.step(&mut doc, c, d, r, hard, strength, mode).unwrap();
            eprintln!("step changed layers={} keys={}", changed.len(), changed.iter().map(|(_, k)| k.len()).sum::<usize>());
        }
        let after = step_probe_hash(&doc);
        let changes = session.take_changes(&doc);
        eprintln!("golden before={:016x}/{} after={:016x}/{} changes_layers={} changes_tiles={}", before.0, before.1, after.0, after.1, changes.len(), changes.iter().map(|(_, t)| t.len()).sum::<usize>());
    }

    #[test]
    #[ignore]
    fn liquify_a3_full_layer_probe() {
        let Some((device, queue)) = step_probe_device() else { eprintln!("skip: no gpu"); return };
        let mut doc = Document::new(3508, 4961);
        step_probe_fill(&mut doc, 0, 3);
        let t0 = std::time::Instant::now();
        let session = Session::new(device, queue, &doc, vec![vec![0]], vec![0], 0, 0);
        let mut session = match session {
            Ok(s) => s,
            Err(e) => panic!("A3 liquify session failed: {e}"),
        };
        eprintln!("a3 session ok in {:.1} ms, tiles={}", t0.elapsed().as_secs_f64() * 1000.0, doc.layers[0].pixels.tiles.len());
        let limits = session.device.limits();
        eprintln!("limits tex={} bind={} buf={}", limits.max_texture_dimension_2d, limits.max_storage_buffer_binding_size, limits.max_buffer_size);
        for i in 0..6 {
            let t1 = std::time::Instant::now();
            let cx = 1500.0 + i as f32 * 70.0;
            let changed = session.step(&mut doc, [cx, 2400.0], [24.0, 0.0], 180.0, 0.6, 0.8, 0).unwrap();
            eprintln!("a3 step {} ok in {:.2} ms, layers={} keys={}", i, t1.elapsed().as_secs_f64() * 1000.0, changed.len(), changed.iter().map(|(_, k)| k.len()).sum::<usize>());
        }
        for i in 0..3 {
            let t1 = std::time::Instant::now();
            let cx = 1700.0 + i as f32 * 200.0;
            let changed = session.step(&mut doc, [cx, 2200.0], [40.0, -20.0], 500.0, 0.4, 0.8, 0).unwrap();
            eprintln!("a3 r500 step {} ok in {:.2} ms, layers={} keys={}", i, t1.elapsed().as_secs_f64() * 1000.0, changed.len(), changed.iter().map(|(_, k)| k.len()).sum::<usize>());
        }
        let changes = session.take_changes(&doc);
        assert!(!changes.is_empty());
    }

    #[test]
    #[ignore = "замер"]
    fn liquify_with_adjust_probe() {
        use paint_core::adjust::{Adjust, CmykScreen, Halftone, LineArt};
        use paint_core::layer::Layer;
        let Some((device, queue)) = step_probe_device() else {
            eprintln!("skip: no gpu");
            return;
        };
        if let Some(g) = paint_gpu_lineart::Gpu::new(device.clone(), queue.clone()) {
            paint_core::document::set_line_art_field_gpu(Some(Arc::new(g)));
        }
        let adj = |a: Adjust| {
            let mut l = Layer::new("adj");
            l.adjust = Some(a);
            l
        };
        let med = |v: &mut Vec<f64>| {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            v[v.len() / 2]
        };
        for (label, kind, n_layers, radius) in [
            ("LineArt-1L-r180", 1usize, 1usize, 180.0f32),
            ("3adj-1L-r180", 3, 1, 180.0),
            ("3adj-4L-r350", 3, 4, 350.0),
            ("3adj-4L-r500", 3, 4, 500.0),
            ("3adj-1L-r500", 3, 1, 500.0),
            ("none-4L-r500", 0, 4, 500.0),
        ] {
            let mut doc = Document::new(3000, 2000);
            for li in 0..n_layers {
                if li > 0 {
                    doc.layers.push(Layer::new("paint"));
                }
                step_probe_fill(&mut doc, li, li as u32 + 1);
            }
            if kind == 1 {
                doc.layers.push(adj(Adjust::LineArt(LineArt::default())));
            } else if kind == 3 {
                doc.layers.push(adj(Adjust::CmykScreenPrint(CmykScreen::default())));
                doc.layers.push(adj(Adjust::Halftone(Halftone::default())));
                doc.layers.push(adj(Adjust::LineArt(LineArt::default())));
            }
            let dr0 = doc.display_render();
            for y in 12..19 {
                for x in 18..29 {
                    std::hint::black_box(doc.render_tile_with((x, y), &dr0));
                }
            }
            let mut session = Session::new(device.clone(), queue.clone(), &doc, vec![vec![0]], vec![0], 0, 0).unwrap();
            let (mut step_v, mut render_v, mut total_v, mut r3x3_v) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            let mut last_keys = 0usize;
            for i in 0..8 {
                let cx = 1500.0 + i as f32 * 24.0;
                let t0 = std::time::Instant::now();
                let changed = session.step(&mut doc, [cx, 1000.0], [24.0, 0.0], radius, 0.6, 0.8, 0).unwrap();
                let t_step = t0.elapsed();
                let keys: Vec<Key> = changed.into_iter().flat_map(|(_, ks)| ks).collect();
                last_keys = keys.len();
                let t1 = std::time::Instant::now();
                if !keys.is_empty() {
                    let dr = doc.display_render_with(None);
                    std::hint::black_box(doc.render_tiles_with(&keys, &dr));
                }
                let t_render = t1.elapsed();
                let mut expanded = keys.clone();
                for &(x, y) in &keys {
                    for dy in -1..=1i32 {
                        for dx in -1..=1i32 {
                            expanded.push((x + dx, y + dy));
                        }
                    }
                }
                expanded.sort_unstable();
                expanded.dedup();
                let t2 = std::time::Instant::now();
                if !expanded.is_empty() {
                    let dr = doc.display_render_with(None);
                    std::hint::black_box(doc.render_tiles_with(&expanded, &dr));
                }
                let t_3x3 = t2.elapsed();
                step_v.push(t_step.as_secs_f64() * 1000.0);
                render_v.push(t_render.as_secs_f64() * 1000.0);
                r3x3_v.push(t_3x3.as_secs_f64() * 1000.0);
                total_v.push((t_step + t_render).as_secs_f64() * 1000.0);
            }
            let total_worst = total_v.iter().cloned().fold(0.0f64, f64::max);
            eprintln!(
                "{label}: keys={last_keys} шаг p50 {:.2} мс, показ CPU p50 {:.2} мс, соседи3x3 p50 {:.2} мс, итого p50 {:.2} мс, худший {:.2} мс",
                med(&mut step_v),
                med(&mut render_v),
                med(&mut r3x3_v),
                med(&mut total_v),
                total_worst
            );
        }
        paint_core::document::set_line_art_field_gpu(None);
    }

    #[test]
    #[ignore]
    fn liquify_3000x2000_probe() {
        let Some((device, queue)) = step_probe_device() else { eprintln!("skip: no gpu"); return };
        let mut doc = Document::new(3000, 2000);
        step_probe_fill(&mut doc, 0, 1);
        let t0 = std::time::Instant::now();
        let mut session = Session::new(device, queue, &doc, vec![vec![0]], vec![0], 0, 0).unwrap();
        eprintln!("new session {:.2} ms tiles={}", t0.elapsed().as_secs_f64() * 1000.0, doc.layers[0].pixels.tiles.len());
        for i in 0..6 {
            let t1 = std::time::Instant::now();
            let cx = 1500.0 + i as f32 * 70.0;
            let changed = session.step(&mut doc, [cx, 1000.0], [24.0, 0.0], 180.0, 0.6, 0.8, 0).unwrap();
            eprintln!("new step {} {:.2} ms keys={}", i, t1.elapsed().as_secs_f64() * 1000.0, changed.iter().map(|(_, k)| k.len()).sum::<usize>());
        }
    }
}
