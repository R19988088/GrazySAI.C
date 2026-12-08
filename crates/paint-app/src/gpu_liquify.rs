//! Пластика (liquify) на видеокарте.
//!
//! Как в C3: при включении инструмента пиксели целевых слоёв целиком уходят в кэш видеопамяти
//! (атлас 64-пиксельных плиток), поле смещения живёт там же. Движение мыши только дописывает
//! поле смещения и пересчитывает затронутые плитки на GPU; процессор получает готовые пиксели
//! обратно и показывает их, но сам ничего не интерполирует. Запись в историю — одна, при смене
//! инструмента (или при закрытии вкладки); отмена возвращает исходные пиксели.

use eframe::wgpu;
use eframe::wgpu::util::DeviceExt;
use paint_core::pixel::Px;
use paint_core::tile::{ColorMap, Key, Tile};
use paint_core::Document;
use std::collections::HashMap;
use std::sync::Arc;

const TILE: i32 = 64;
const TILE_LEN: usize = 4096;
/// Больше 4096 плиток (16 млн точек) на сессию не берём: атлас 4096×4096 уже 128 МБ.
const MAX_SLOTS: u32 = 4096;

const SHADER: &str = r#"
struct U {
    // center.xy, pointer delta.xy
    cd: vec4<f32>,
    // radius, hard radius, strength, mode (0 — сдвиг)
    pr: vec4<f32>,
    // canvas w, h, tiles x, tiles y
    cv: vec4<u32>,
    // atlas span, slots per row, layer index, unused
    at: vec4<u32>,
};

fn atlas_xy(u: U, slot: u32, local: vec2<i32>) -> vec2<i32> {
    return vec2<i32>(i32(slot % u.at.y) * 64 + local.x, i32(slot / u.at.y) * 64 + local.y);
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
@group(0) @binding(1) var upd_dst: texture_storage_2d<rg32float, write>;
@group(0) @binding(2) var<storage, read> upd_table: array<u32>;
@group(0) @binding(3) var<storage, read> upd_tiles: array<vec2<u32>>;
@group(0) @binding(4) var<uniform> upd_u: U;

fn upd_px(g: vec2<i32>) -> vec2<f32> {
    if (g.x < 0 || g.y < 0 || g.x >= i32(upd_u.cv.x) || g.y >= i32(upd_u.cv.y)) { return vec2<f32>(0.0); }
    let t = vec2<u32>(u32(g.x) / 64u, u32(g.y) / 64u);
    let s = upd_table[t.y * upd_u.cv.z + t.x];
    if (s == 0xffffffffu) { return vec2<f32>(0.0); }
    return textureLoad(upd_prev, atlas_xy(upd_u, s, vec2<i32>(i32(u32(g.x) % 64u), i32(u32(g.y) % 64u))), 0).xy;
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
    textureStore(upd_dst, atlas_xy(upd_u, slot, local), vec4<f32>(next.x, next.y, 0.0, 0.0));
}

// Перенос обновлённых плиток из временного поля в постоянное.
@group(0) @binding(0) var copy_src: texture_2d<f32>;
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
    let p = atlas_xy(copy_u, s, local);
    textureStore(copy_dst, p, textureLoad(copy_src, p, 0));
}

// Итог: смещённый исходный слой (для каждой плитки — 64×64 пикселей).
@group(0) @binding(0) var atlas: texture_2d<u32>;
@group(0) @binding(1) var<storage, read> lookup: array<u32>;
@group(0) @binding(2) var disp_tex: texture_2d<f32>;
@group(0) @binding(3) var<storage, read> disp_table: array<u32>;
@group(0) @binding(4) var<storage, read> tiles: array<vec2<u32>>;
@group(0) @binding(5) var<storage, read_write> out_px: array<vec4<u32>>;
@group(0) @binding(6) var<uniform> u: U;

fn source_px(layer: u32, g: vec2<i32>) -> vec4<f32> {
    if (g.x < 0 || g.y < 0 || g.x >= i32(u.cv.x) || g.y >= i32(u.cv.y)) { return vec4<f32>(0.0); }
    let t = vec2<u32>(u32(g.x) / 64u, u32(g.y) / 64u);
    let s = lookup[layer * u.cv.z * u.cv.w + t.y * u.cv.z + t.x];
    if (s == 0xffffffffu) { return vec4<f32>(0.0); }
    let v = textureLoad(atlas, atlas_xy(u, s, vec2<i32>(i32(u32(g.x) % 64u), i32(u32(g.y) % 64u))), 0);
    return vec4<f32>(f32(v.x), f32(v.y), f32(v.z), f32(v.w)) * (1.0 / 32768.0);
}

// Бикубический отсчёт (Catmull-Rom), как в C3: 4×4 точек, края — clamp.
fn source_cubic(layer: u32, p: vec2<f32>) -> vec4<f32> {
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
            value += source_px(layer, q) * wx * wy;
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
    return textureLoad(disp_tex, atlas_xy(u, s, vec2<i32>(i32(u32(g.x) % 64u), i32(u32(g.y) % 64u))), 0).xy;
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
        out_px[dst] = vec4<u32>(0u);
        return;
    }
    let d = disp_at(vec2<f32>(g) + vec2<f32>(0.5));
    let p = vec2<f32>(f32(g.x) + 0.5, f32(g.y) + 0.5) + d;
    let c = source_cubic(u.at.z, p);
    out_px[dst] = vec4<u32>(
        u32(round(c.x * 32768.0)), u32(round(c.y * 32768.0)),
        u32(round(c.z * 32768.0)), u32(round(c.w * 32768.0)));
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
    /// Пиксели на момент последней записи истории. По ним считается очередной шаг, чтобы
    /// каждый мазок пластики ложился отдельной записью, а не всей сессией сразу.
    baseline: ColorMap,
    slots: HashMap<Key, u32>,
}

/// Изменения плиток от `baseline` к `current`; после вызова `baseline` становится равен
/// `current`, поэтому следующий вызов даст только следующий шаг.
fn take_tile_changes(baseline: &mut ColorMap, current: &ColorMap) -> Vec<(Key, Option<Tile<Px>>)> {
    let mut keys: Vec<Key> = current.tiles.keys().copied().collect();
    keys.extend(baseline.tiles.keys().copied());
    keys.sort_unstable();
    keys.dedup();
    let mut tiles = Vec::new();
    for key in keys {
        let now = current.tiles.get(&key);
        let before = baseline.tiles.get(&key).cloned();
        if now != before.as_ref() {
            // граница истории — новые пиксели этой плитки
            match now {
                Some(tile) => {
                    baseline.tiles.insert(key, tile.clone());
                }
                None => {
                    baseline.tiles.remove(&key);
                }
            }
            tiles.push((key, before));
        }
    }
    tiles
}

pub struct Session {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    span: u32,
    slots_row: u32,
    grid: [u32; 2],
    canvas: [u32; 2],
    atlas: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    lookup: wgpu::Buffer,
    layers: Vec<LayerCache>,
    disp: wgpu::Texture,
    disp_view: wgpu::TextureView,
    disp_tmp: wgpu::Texture,
    disp_tmp_view: wgpu::TextureView,
    disp_table: wgpu::Buffer,
    disp_map: HashMap<Key, u32>,
    disp_slots: u32,
    clear_pipeline: wgpu::ComputePipeline,
    clear_layout: wgpu::BindGroupLayout,
    clear_uniform: wgpu::Buffer,
    update_pipeline: wgpu::ComputePipeline,
    update_layout: wgpu::BindGroupLayout,
    copy_pipeline: wgpu::ComputePipeline,
    copy_layout: wgpu::BindGroupLayout,
    warp_pipeline: wgpu::ComputePipeline,
    warp_layout: wgpu::BindGroupLayout,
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

fn texture(device: &wgpu::Device, size: u32, format: wgpu::TextureFormat, usage: wgpu::TextureUsages, label: &str) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

impl Session {
    /// `targets` — уже собранные обычные слои (путь и исходные пиксели).
    pub fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>, doc: &Document, targets: Vec<(Vec<usize>, ColorMap)>, selected: Vec<usize>, target: u8, tab: usize) -> Result<Self, String> {
        let total: usize = targets.iter().map(|(_, p)| p.tiles.len()).sum();
        if total == 0 {
            return Err("Нет пикселей для пластики".into());
        }
        if total as u32 > MAX_SLOTS {
            return Err("Слишком много плиток для пластики (больше 16 млн точек)".into());
        }
        let canvas_tiles = doc.width.div_ceil(TILE as u32) * doc.height.div_ceil(TILE as u32);
        let span = if canvas_tiles <= 1024 { 2048 } else { 4096 };
        let limit = device.limits().max_texture_dimension_2d;
        if span > limit {
            return Err("Холст слишком велик для пластики на этой видеокарте".into());
        }
        let grid = [doc.width.div_ceil(TILE as u32), doc.height.div_ceil(TILE as u32)];
        let slots_row = span / 64;
        let max_slots = slots_row * slots_row;
        if total as u32 > max_slots {
            return Err("Слишком много плиток для пластики".into());
        }

        device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let atlas = texture(&device, span, wgpu::TextureFormat::Rgba16Uint, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, "liquify_atlas");
        let atlas_view = atlas.create_view(&Default::default());
        let mut lookup = vec![u32::MAX; targets.len() * (grid[0] * grid[1]) as usize];
        let mut layers = Vec::with_capacity(targets.len());
        let mut slot = 0u32;
        for (index, (path, pixels)) in targets.into_iter().enumerate() {
            let mut slots = HashMap::new();
            for (key, tile) in &pixels.tiles {
                if key.0 < 0 || key.1 < 0 || key.0 as u32 >= grid[0] || key.1 as u32 >= grid[1] {
                    continue;
                }
                let s = slot;
                slot += 1;
                slots.insert(*key, s);
                lookup[index * (grid[0] * grid[1]) as usize + (key.1 as u32 * grid[0] + key.0 as u32) as usize] = s;
                let origin = wgpu::Origin3d { x: (s % slots_row) * 64, y: (s / slots_row) * 64, z: 0 };
                let bytes = unsafe { std::slice::from_raw_parts(tile.0.as_ptr() as *const u8, TILE_LEN * 8) };
                queue.write_texture(
                    wgpu::ImageCopyTexture { texture: &atlas, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                    bytes,
                    wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(64 * 8), rows_per_image: None },
                    wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                );
            }
            layers.push(LayerCache { path, baseline: pixels, slots });
        }
        let lookup = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("liquify_lookup"), contents: &lookup.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(), usage: wgpu::BufferUsages::STORAGE });

        let disp = texture(&device, span, wgpu::TextureFormat::Rg32Float, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING, "liquify_disp");
        let disp_view = disp.create_view(&Default::default());
        let disp_tmp = texture(&device, span, wgpu::TextureFormat::Rg32Float, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING, "liquify_disp_tmp");
        let disp_tmp_view = disp_tmp.create_view(&Default::default());

        // Плитки с содержимым получают место в поле смещения сразу.
        let mut disp_map = HashMap::new();
        for layer in &layers {
            for key in layer.slots.keys() {
                if !disp_map.contains_key(key) && (disp_map.len() as u32) < MAX_SLOTS {
                    disp_map.insert(*key, disp_map.len() as u32);
                }
            }
        }
        let mut table = vec![u32::MAX; (grid[0] * grid[1]) as usize];
        for (key, s) in &disp_map {
            table[(key.1 as u32 * grid[0] + key.0 as u32) as usize] = *s;
        }
        let disp_table = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("liquify_disp_table"), contents: &table.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(), usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST });
        let disp_slots = disp_map.len() as u32;

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("gpu_liquify"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let t2f = |binding| bind_entry(binding, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false });
        let t2u = |binding| bind_entry(binding, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Uint, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false });
        let st = |binding| bind_entry(binding, wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format: wgpu::TextureFormat::Rg32Float, view_dimension: wgpu::TextureViewDimension::D2 });
        let uni = |binding| bind_entry(binding, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None });

        let clear_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("liquify_clear"), entries: &[st(0), bind_entry(1, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None })] });
        let update_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("liquify_update"), entries: &[t2f(0), st(1), bind_entry(2, storage(true)), bind_entry(3, storage(true)), uni(4)] });
        let copy_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("liquify_copy"), entries: &[t2f(0), st(1), bind_entry(2, storage(true)), bind_entry(3, storage(true)), uni(4)] });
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
            contents: &[span, span, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        let session = Self {
            device, queue, span, slots_row, grid, canvas: [doc.width, doc.height], atlas, atlas_view, lookup, layers, disp, disp_view, disp_tmp, disp_tmp_view, disp_table, disp_map, disp_slots,
            clear_pipeline, clear_layout, clear_uniform, update_pipeline, update_layout, copy_pipeline, copy_layout, warp_pipeline, warp_layout,
            mark: doc.history_mark(), changed: false, selected, target, mode: 0, tab,
        };
        session.clear_disp();
        let device = session.device.clone();
        let (e1, e2) = (pollster::block_on(device.pop_error_scope()), pollster::block_on(device.pop_error_scope()));
        if let Some(e) = e2.iter().chain(&e1).next() {
            return Err(format!("Пластика недоступна: {e}"));
        }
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
            pass.dispatch_workgroups(self.span.div_ceil(8), self.span.div_ceil(8), 1);
        }
        self.queue.submit(Some(enc.finish()));
    }

    fn ensure_disp(&mut self, keys: &[Key]) -> Result<(), String> {
        for key in keys {
            if self.disp_map.contains_key(key) {
                continue;
            }
            if self.disp_slots >= self.slots_row * self.slots_row {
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

    fn tile_list(&self, tiles: &[Key]) -> wgpu::Buffer {
        let data: Vec<u8> = tiles.iter().flat_map(|k| [k.0 as u32, k.1 as u32]).flat_map(|v| v.to_le_bytes()).collect();
        self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("liquify_tiles"), contents: &data, usage: wgpu::BufferUsages::STORAGE })
    }

    fn uni(&self, center: [f32; 2], delta: [f32; 2], radius: f32, hardness: f32, strength: f32, mode: u8, layer: u32) -> Uni {
        Uni {
            cd: [center[0], center[1], delta[0], delta[1]],
            pr: [radius, radius * hardness.clamp(0.0, 1.0), strength.clamp(0.0, 1.0), mode as f32],
            cv: [self.canvas[0], self.canvas[1], self.grid[0], self.grid[1]],
            at: [self.span, self.slots_row, layer, 0],
        }
    }

    fn uniform(&self, u: Uni) -> wgpu::Buffer {
        self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("liquify_u"), contents: &u.bytes(), usage: wgpu::BufferUsages::UNIFORM })
    }

    /// Один шаг пластики: сдвиг поля и пересчёт плиток вокруг кисти.
    pub fn step(&mut self, doc: &mut Document, center: [f32; 2], delta: [f32; 2], radius: f32, hardness: f32, strength: f32, mode: u8) -> Result<Vec<(Vec<usize>, Vec<Key>)>, String> {
        // Как в C3 (`encodeStep`): страницы только вокруг кисти, без раздувания на весь
        // максимальный сдвиг поля. Источник всё равно читается по глобальным координатам.
        let padding = radius + (delta[0] * delta[0] + delta[1] * delta[1]).sqrt() + 3.0;
        let x0 = ((center[0] - padding).floor() as i32).div_euclid(TILE).max(0);
        let y0 = ((center[1] - padding).floor() as i32).div_euclid(TILE).max(0);
        let x1 = ((center[0] + padding).ceil() as i32).div_euclid(TILE).min(self.grid[0] as i32 - 1);
        let y1 = ((center[1] + padding).ceil() as i32).div_euclid(TILE).min(self.grid[1] as i32 - 1);
        if x0 > x1 || y0 > y1 {
            return Ok(Vec::new());
        }
        let tiles: Vec<Key> = (y0..=y1).flat_map(|y| (x0..=x1).map(move |x| (x, y))).collect();
        self.ensure_disp(&tiles)?;
        let list = self.tile_list(&tiles);
        let u = self.uniform(self.uni(center, delta, radius, hardness, strength, mode, 0));

        // Поле смещения: считаем во временную текстуру, затем переносим только эти плитки.
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("liquify_update"),
            layout: &self.update_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.disp_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.disp_tmp_view) },
                wgpu::BindGroupEntry { binding: 2, resource: self.disp_table.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: list.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: u.as_entire_binding() },
            ],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.update_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(tiles.len() as u32, 8, 8);
        }
        // Копирование обновлённых плиток обратно в постоянное поле.
        let copy_u = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("liquify_copy_u"),
            contents: &self.uni(center, delta, radius, hardness, strength, mode, 0).bytes(),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let copy_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("liquify_copy"),
            layout: &self.copy_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.disp_tmp_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.disp_view) },
                wgpu::BindGroupEntry { binding: 2, resource: self.disp_table.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: list.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: copy_u.as_entire_binding() },
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.copy_pipeline);
            pass.set_bind_group(0, &copy_bg, &[]);
            pass.dispatch_workgroups(tiles.len() as u32, 8, 8);
        }
        self.queue.submit(Some(enc.finish()));
        // Не ждём CPU-синхронизацией: warp-проход читает это поле в том же queue и будет
        // отправлен сразу следом, так что GPU успевает выполнить update+copy, пока CPU
        // кодирует следующий проход. Раньше здесь стоял полный `poll(Wait)` на каждый шаг.
        self.warp_layers(doc, &tiles, &list, center, delta, radius, hardness, strength, mode)
    }

    fn warp_layers(&mut self, doc: &mut Document, tiles: &[Key], list: &wgpu::Buffer, center: [f32; 2], delta: [f32; 2], radius: f32, hardness: f32, strength: f32, mode: u8) -> Result<Vec<(Vec<usize>, Vec<Key>)>, String> {
        let mut changed = Vec::new();
        let byte_len = tiles.len() as u64 * TILE_LEN as u64 * 16;
        let read = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("liquify_read"), size: byte_len, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        for li in 0..self.layers.len() {
            let out = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("liquify_out"),
                size: byte_len,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let u = self.uniform(self.uni(center, delta, radius, hardness, strength, mode, li as u32));
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("liquify_warp"),
                layout: &self.warp_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.atlas_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: self.lookup.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.disp_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: self.disp_table.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: list.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: out.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: u.as_entire_binding() },
                ],
            });
            let mut enc = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.warp_pipeline);
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(tiles.len() as u32, 8, 8);
            }
            enc.copy_buffer_to_buffer(&out, 0, &read, 0, byte_len);
            self.queue.submit(Some(enc.finish()));
            let slice = read.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r.is_ok()); });
            self.device.poll(wgpu::Maintain::Wait);
            if !rx.recv().unwrap_or(false) {
                return Err("Не удалось прочитать результат пластики".into());
            }
            let path = self.layers[li].path.clone();
            let mut keys = Vec::new();
            {
                let data = slice.get_mapped_range();
                let Some(layer) = doc.layer_mut(&path) else {
                    read.unmap();
                    continue;
                };
                for (ti, key) in tiles.iter().enumerate() {
                    let base = ti * TILE_LEN * 16;
                    let mut px = vec![[0u16; 4]; TILE_LEN];
                    for i in 0..TILE_LEN {
                        let o = base + i * 16;
                        px[i] = [u16::from_le_bytes([data[o], data[o + 1]]), u16::from_le_bytes([data[o + 4], data[o + 5]]), u16::from_le_bytes([data[o + 8], data[o + 9]]), u16::from_le_bytes([data[o + 12], data[o + 13]])];
                    }
                    if px.iter().all(|p| *p == [0; 4]) {
                        layer.pixels.tiles.remove(key);
                    } else {
                        layer.pixels.tiles.insert(*key, Tile(px.into_boxed_slice()));
                    }
                    keys.push(*key);
                }
            }
            read.unmap();
            changed.push((path, keys));
        }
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
            let tiles = take_tile_changes(&mut layer.baseline, &current.pixels);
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
                let mut all: Vec<Key> = target.pixels.tiles.keys().copied().collect();
                all.extend(layer.baseline.tiles.keys().copied());
                all.sort_unstable();
                all.dedup();
                keys.extend(all.iter().copied());
                target.pixels = layer.baseline.clone();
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
        let mut baseline = ColorMap::new();
        baseline.tiles.insert(key, tile(1));

        let mut first = ColorMap::new();
        first.tiles.insert(key, tile(2));
        let changes = take_tile_changes(&mut baseline, &first);
        assert_eq!(changes, vec![(key, Some(tile(1)))]);
        assert_eq!(baseline.tiles.get(&key), Some(&tile(2)));

        // второй мазок: в истории должен быть именно снимок после первого, а не исходный
        let mut second = ColorMap::new();
        second.tiles.insert(key, tile(3));
        let changes = take_tile_changes(&mut baseline, &second);
        assert_eq!(changes, vec![(key, Some(tile(2)))]);
        assert_eq!(baseline.tiles.get(&key), Some(&tile(3)));

        // без изменений — пустой шаг
        assert!(take_tile_changes(&mut baseline, &second).is_empty());
    }

    #[test]
    fn liquify_history_sees_new_and_removed_tiles() {
        let mut baseline = ColorMap::new();
        baseline.tiles.insert((0, 0), tile(1));

        // плитка появилась
        let mut with_new = ColorMap::new();
        with_new.tiles.insert((0, 0), tile(1));
        with_new.tiles.insert((1, 0), tile(7));
        let changes = take_tile_changes(&mut baseline, &with_new);
        assert_eq!(changes, vec![((1, 0), None)]);
        assert!(baseline.tiles.contains_key(&(1, 0)));

        // плитка исчезла
        let empty = ColorMap::new();
        let changes = take_tile_changes(&mut baseline, &empty);
        let mut keys: Vec<Key> = changes.iter().map(|(key, _)| *key).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec![(0, 0), (1, 0)]);
        assert_eq!(changes.iter().find(|(key, _)| *key == (1, 0)).unwrap().1, Some(tile(7)));
        assert!(baseline.tiles.is_empty());
    }
}
