//!显示合成搬到 видеокарту: во время мазка экранные плитки обновляются шейдером прямо в
//! GPU-текстуры, без расчёта на процессоре, без чтения кадров обратно и без загрузки
//! перекодированных пикселей через egui. Процессор считает только сами отпечатки кисти
//! (маску слоя); сведение стопки слоёв и уменьшение LOD — на видеокарте.
//!
//! Слой-атлас обновляется по известным изменённым плиткам активного слоя; остальные слои
//! загружаются лениво один раз и переиспользуются. Любая ошибка/непригодная стопка —
//! вызывающий продолжает обычным путём (процессор), кадр не остаётся старым.

use eframe::egui;
use eframe::egui_wgpu;
use eframe::wgpu;
use paint_core::document::{GpuOp, GpuStack};
use paint_core::tile::{Key, TILE};
use paint_core::Document;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

const SHADER: &str = r#"
struct E { slot: u32, mode: u32, op: f32, pad: u32 };
struct P { bg: vec4<f32>, one: f32, pages: u32, isolate: u32, positive: u32, k: u32, pad0: u32, pad1: u32, coeff: vec4<f32> };
@group(0) @binding(0) var atlas: texture_2d_array<u32>;
@group(0) @binding(1) var<storage, read> entries: array<E>;
@group(0) @binding(2) var<uniform> p: P;
@group(0) @binding(3) var<storage, read> lut: array<u32>;
@group(0) @binding(4) var<storage, read> curve_lut: array<u32>;

fn dodge(b: f32, s: f32) -> f32 {
    if (b <= 0.0) { return 0.0; }
    if (s >= 1.0) { return 1.0; }
    return min(b / (1.0 - s), 1.0);
}
fn burn(b: f32, s: f32) -> f32 {
    if (b >= 1.0) { return 1.0; }
    if (s <= 0.0) { return 0.0; }
    return 1.0 - min((1.0 - b) / s, 1.0);
}
fn hard(b: f32, s: f32) -> f32 {
    if (s <= 0.5) { return b * 2.0 * s; }
    let s2 = 2.0 * s - 1.0;
    return b + s2 - b * s2;
}
fn vivid(b: f32, s: f32) -> f32 {
    if (s <= 0.5) { return burn(b, 2.0 * s); }
    return dodge(b, 2.0 * s - 1.0);
}
fn channel(m: u32, b: f32, s: f32) -> f32 {
    switch m {
        case 0u: { return s; }
        case 1u: { return b * s; }
        case 2u: { return b + s - b * s; }
        case 3u: { return hard(s, b); }
        case 4u, 18u: { return min(b, s); }
        case 5u, 19u: { return max(b, s); }
        case 6u, 22u: { return dodge(b, s); }
        case 7u, 21u: { return burn(b, s); }
        case 8u, 16u: { return min(b + s, 1.0); }
        case 9u, 17u: { return max(b + s - 1.0, 0.0); }
        case 10u: { return hard(b, s); }
        case 11u: {
            if (s <= 0.5) { return b - (1.0 - 2.0 * s) * b * (1.0 - b); }
            var d = sqrt(b);
            if (b <= 0.25) { d = ((16.0 * b - 12.0) * b + 4.0) * b; }
            return b + (2.0 * s - 1.0) * (d - b);
        }
        case 12u: { return abs(b - s); }
        case 13u: { return b + s - 2.0 * b * s; }
        case 14u: { return max(b - s, 0.0); }
        case 15u: {
            if (s <= 0.0) { return 1.0; }
            return min(b / s, 1.0);
        }
        case 23u, 24u: { return vivid(b, s); }
        case 20u, 25u: { return clamp(b + 2.0 * s - 1.0, 0.0, 1.0); }
        case 26u: {
            if (s <= 0.5) { return min(b, 2.0 * s); }
            return max(b, 2.0 * s - 1.0);
        }
        default: {}
    }
    if (b + s >= 1.0) { return 1.0; }
    return 0.0;
}
fn lum(c: vec3<f32>) -> f32 { return 0.30 * c.r + 0.59 * c.g + 0.11 * c.b; }
fn composite(m: u32, dst: vec4<f32>, src: vec4<f32>, op: f32) -> vec4<f32> {
    let sa = src.a * op;
    if (sa <= 0.0) { return dst; }
    let da = dst.a;
    let oa = sa + da - sa * da;
    if (m == 16u) { return vec4<f32>(min(dst.rgb + src.rgb * op, vec3<f32>(oa)), oa); }
    if (m == 17u && da > 0.0) {
        let lack = sa - src.rgb * op;
        return vec4<f32>(max(dst.rgb - lack * da, vec3<f32>(0.0)) + src.rgb * op * (1.0 - da), oa);
    }
    if ((m >= 20u && m <= 23u) && da > 0.0) {
        var neutral = 0.5;
        var base = 25u;
        if (m == 21u) { neutral = 1.0; base = 7u; }
        if (m == 22u) { neutral = 0.0; base = 6u; }
        if (m == 23u) { base = 24u; }
        let c = src.rgb / src.a;
        let b = dst.rgb / da;
        let s = neutral + (c - vec3<f32>(neutral)) * sa;
        return vec4<f32>(sa * (1.0 - da) * c + da * vec3<f32>(channel(base, b.r, s.r), channel(base, b.g, s.g), channel(base, b.b, s.b)), oa);
    }
    if ((m == 18u || m == 19u) && da > 0.0) {
        let b = dst.rgb / da;
        let s = src.rgb / src.a;
        var mixed = b;
        if ((lum(s) < lum(b)) == (m == 18u)) { mixed = s; }
        return vec4<f32>(sa * (1.0 - da) * s + da * (1.0 - sa) * b + sa * da * mixed, oa);
    }
    if (m == 0u || da <= 0.0) { return vec4<f32>(src.rgb * op + dst.rgb * (1.0 - sa), oa); }
    let s = src.rgb / src.a;
    let b = dst.rgb / da;
    let mixed = vec3<f32>(channel(m, b.r, s.r), channel(m, b.g, s.g), channel(m, b.b, s.b));
    return vec4<f32>(sa * (1.0 - da) * s + da * (1.0 - sa) * b + sa * da * mixed, oa);
}
fn apply_bc(cin: vec4<f32>) -> vec4<f32> {
    if (cin.a <= 0.0) { return cin; }
    if (cin.a == 1.0) {
        let rgb = clamp(cin.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        let q = vec3<u32>(floor(rgb * 32768.0 + vec3<f32>(0.5)));
        return vec4<f32>(
            f32(lut[min(q.r, 32768u)]) * p.one,
            f32(lut[min(q.g, 32768u)]) * p.one,
            f32(lut[min(q.b, 32768u)]) * p.one,
            1.0,
        );
    }
    let qa = floor(clamp(cin.a, 0.0, 1.0) * 32768.0 + 0.5);
    if (qa <= 0.0) { return cin; }
    let q = vec3<f32>(
        min(floor(clamp(cin.r, 0.0, 1.0) * 32768.0 + 0.5), qa),
        min(floor(clamp(cin.g, 0.0, 1.0) * 32768.0 + 0.5), qa),
        min(floor(clamp(cin.b, 0.0, 1.0) * 32768.0 + 0.5), qa),
    );
    var t = p.coeff.x * q + vec3<f32>(p.coeff.y * qa);
    if (p.positive != 0u) { t = min(t, vec3<f32>(qa)); } else { t = max(t, vec3<f32>(0.0)); }
    let u = clamp(t * p.coeff.z + vec3<f32>(qa * p.coeff.w), vec3<f32>(0.0), vec3<f32>(qa));
    let v = (floor(u + vec3<f32>(0.5)) * p.one / cin.a) * cin.a;
    return vec4<f32>(v, cin.a);
}
fn apply_curves(cin: vec4<f32>) -> vec4<f32> {
    if (cin.a <= 0.0) { return cin; }
    let qa = u32(floor(clamp(cin.a, 0.0, 1.0) * 32768.0 + 0.5));
    if (qa == 0u) { return cin; }
    let qr = min(u32(floor(clamp(cin.r, 0.0, 1.0) * 32768.0 + 0.5)), qa);
    let qg = min(u32(floor(clamp(cin.g, 0.0, 1.0) * 32768.0 + 0.5)), qa);
    let qb = min(u32(floor(clamp(cin.b, 0.0, 1.0) * 32768.0 + 0.5)), qa);
    var o = vec3<u32>(0u);
    if (qa == 32768u) {
        o = vec3<u32>(curve_lut[qr], curve_lut[32769u + qg], curve_lut[65538u + qb]);
    } else {
        let kr = min((qr * 32768u + qa / 2u) / qa, 32768u);
        let kg = min((qg * 32768u + qa / 2u) / qa, 32768u);
        let kb = min((qb * 32768u + qa / 2u) / qa, 32768u);
        o = vec3<u32>(
            (curve_lut[kr] * qa + 16384u) >> 15u,
            (curve_lut[32769u + kg] * qa + 16384u) >> 15u,
            (curve_lut[65538u + kb] * qa + 16384u) >> 15u,
        );
    }
    return vec4<f32>(f32(o.r) * p.one, f32(o.g) * p.one, f32(o.b) * p.one, cin.a);
}
fn shade(r: vec2<u32>, lx: u32, ly: u32) -> u32 {
    var c = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    if (p.isolate == 0u) { c = p.bg; }
    for (var i = r.x; i < r.x + r.y; i++) {
        let e = entries[i];
        if (e.slot == 4294967295u) {
            c = apply_bc(c);
            continue;
        }
        if (e.slot == 4294967294u) {
            c = apply_curves(c);
            continue;
        }
        let at = vec2<u32>((e.slot % 64u) * 64u + lx, ((e.slot / 64u) % 64u) * 64u + ly);
        let v = textureLoad(atlas, at, e.slot / 4096u, 0);
        if (v.a == 0u) { continue; }
        c = composite(e.mode, c, vec4<f32>(v) * p.one, e.op);
    }
    if (p.isolate != 0u) {
        c = vec4<f32>(c.rgb + p.bg.rgb * (1.0 - c.a), 1.0);
    }
    let a = floor(clamp(c.a, 0.0, 1.0) * 32768.0 + 0.5);
    var px = 0u;
    if (a > 0.0) {
        let q = min(floor(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * 32768.0 + vec3<f32>(0.5)), vec3<f32>(a));
        let o = vec3<u32>(floor((q * 255.0 + vec3<f32>(floor(a / 2.0))) / a));
        px = o.r | (o.g << 8u) | (o.b << 16u) | (u32(floor((a * 255.0 + 16384.0) / 32768.0)) << 24u);
    }
    return px;
}

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) range: vec2<u32>,
    @location(1) @interpolate(flat) level: u32,
    @location(2) local: vec2<f32>,
}

@vertex
fn vs(@builtin(vertex_index) vi: u32, @location(0) a: vec4<u32>, @location(1) b: vec4<u32>) -> VOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let q = corners[vi];
    let cs = f32(b.x);
    let x = f32(a.z) + q.x * cs;
    let y = f32(a.w) + q.y * cs;
    var o: VOut;
    o.pos = vec4<f32>(x * 2.0 / 256.0 - 1.0, 1.0 - y * 2.0 / 256.0, 0.0, 1.0);
    o.range = a.xy;
    o.level = b.y;
    o.local = vec2<f32>(q.x * cs, q.y * cs);
    return o;
}

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    let cs = 64u >> in.level;
    let lx = min(u32(floor(in.local.x)), cs - 1u);
    let ly = min(u32(floor(in.local.y)), cs - 1u);
    let k = 1u << in.level;
    var rgb = vec3<u32>(0u);
    if (k == 1u) {
        let px = shade(in.range, lx, ly);
        rgb = vec3<u32>(px & 255u, (px >> 8u) & 255u, (px >> 16u) & 255u);
    } else {
        var acc = vec3<u32>(0u);
        for (var yy = 0u; yy < k; yy++) {
            for (var xx = 0u; xx < k; xx++) {
                let px = shade(in.range, lx * k + xx, ly * k + yy);
                acc += vec3<u32>(px & 255u, (px >> 8u) & 255u, (px >> 16u) & 255u);
            }
        }
        let d = k * k;
        rgb = acc / vec3<u32>(d);
    }
    return vec4<f32>(f32(rgb.r) / 255.0, f32(rgb.g) / 255.0, f32(rgb.b) / 255.0, 1.0);
}
"#;

const PER_PAGE: u32 = 4096;
const DT: u32 = 256;

/// Ресурсы одной экранной плитки на видеокарте (сама текстура — `Rgba8UnormSrgb`,
/// рисуем в неё через view `Rgba8Unorm`, чтобы записать готовые sRGB-байты без гамма-правки).
pub(crate) struct GpuTileInner {
    pub(crate) texture: wgpu::Texture,
    pub(crate) render_view: wgpu::TextureView,
}

pub(crate) struct GpuTileTex {
    pub(crate) id: egui::TextureId,
    inner: Arc<GpuTileInner>,
    renderer: Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>>,
    pub(crate) options: egui::TextureOptions,
}

impl GpuTileTex {
    pub(crate) fn inner(&self) -> Arc<GpuTileInner> {
        self.inner.clone()
    }
}

impl Drop for GpuTileTex {
    fn drop(&mut self) {
        self.renderer.write().free_texture(&self.id);
    }
}

struct Atlas {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

#[derive(Clone, Copy)]
struct Slot {
    slot: u32,
    last: u64,
}

struct PendingPass {
    target: Arc<GpuTileInner>,
    start: usize,
    count: usize,
}

struct Pending {
    entries: Vec<[u32; 4]>,
    instances: Vec<[u32; 8]>,
    passes: Vec<PendingPass>,
}

pub(crate) struct GpuState {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    renderer: Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>>,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    atlas: Option<Atlas>,
    pages: u32,
    /// (uid слоя, ключ плитки) → место в атласе.
    slots: HashMap<(u64, Key), Slot>,
    free: Vec<u32>,
    used: HashSet<u32>,
    frame: u64,
    lut_buf: wgpu::Buffer,
    lut_key: Option<(i32, i32)>,
    curve_buf: wgpu::Buffer,
    curve_key: Option<Arc<paint_core::curves::CurveLuts>>,
    params: [u8; 64],
    pending: Option<Pending>,
    entry_buf: Option<wgpu::Buffer>,
    inst_buf: Option<wgpu::Buffer>,
    uniform_buf: Option<wgpu::Buffer>,
    last_build: std::time::Duration,
    /// (ключ плитки, слот атласа) для копирования готовых `view`-плиток видеопамяти.
    preview_copies: Vec<(Key, u32)>,
}

static STATE: OnceLock<Mutex<Option<GpuState>>> = OnceLock::new();

fn state_cell() -> &'static Mutex<Option<GpuState>> {
    STATE.get_or_init(|| Mutex::new(None))
}

pub(crate) fn set_current(
    device: &Arc<wgpu::Device>,
    queue: &Arc<wgpu::Queue>,
    renderer: Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>>,
) {
    if std::env::var("PAINT_GPU_LIVE").as_deref() == Ok("off") {
        return;
    }
    let mut g = state_cell().lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() {
        return;
    }
    if let Some(st) = GpuState::new(device.clone(), queue.clone(), renderer) {
        *g = Some(st);
    }
}

pub(crate) fn ready() -> bool {
    state_cell().lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

pub(crate) fn lock() -> Option<std::sync::MutexGuard<'static, Option<GpuState>>> {
    let g = state_cell().lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() {
        Some(g)
    } else {
        None
    }
}

/// Полностью забыть содержимое атласа слоёв (после правки вне мазка).
pub(crate) fn invalidate_tiles() {
    let mut g = state_cell().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(st) = g.as_mut() {
        st.slots.clear();
        st.free = (0..st.pages * PER_PAGE).rev().collect();
        st.used.clear();
        st.preview_copies.clear();
    }
}

impl GpuState {
    fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        renderer: Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>>,
    ) -> Option<Self> {
        let limits = device.limits();
        if limits.max_texture_dimension_2d < 4096 || limits.max_texture_array_layers < 1 {
            return None;
        }
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_live"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let storage = |read_only| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_live"),
            entries: &[
                entry(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Uint, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false }),
                entry(1, storage(true)),
                entry(2, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                entry(3, storage(true)),
                entry(4, storage(true)),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_live"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gpu_live"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: "vs",
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 32,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Uint32x4, 1 => Uint32x4],
                }],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "fs",
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview: None,
            cache: None,
        });
        let lut_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_live_lut"),
            size: 32769 * 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let curve_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_live_curves"),
            size: 3 * paint_core::curves::LUT_LEN as u64 * 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Some(GpuState {
            device,
            queue,
            renderer,
            pipeline,
            layout,
            atlas: None,
            pages: 0,
            slots: HashMap::new(),
            free: Vec::new(),
            used: HashSet::new(),
            frame: 0,
            lut_buf,
            lut_key: None,
            curve_buf,
            curve_key: None,
            params: [0; 64],
            pending: None,
            entry_buf: None,
            inst_buf: None,
            uniform_buf: None,
            last_build: std::time::Duration::ZERO,
            preview_copies: Vec::new(),
        })
    }

    pub(crate) fn ensure_atlas(&mut self, total_tiles: usize, layers: usize) -> bool {
        let limits = self.device.limits();
        let need = ((total_tiles.max(1) * layers.max(1) + PER_PAGE as usize - 1) / PER_PAGE as usize) as u32;
        let need = need.max(1);
        if let Some(_a) = &self.atlas {
            if self.pages >= need {
                return true;
            }
        }
        let pages = need.min(16).min(limits.max_texture_array_layers);
        if pages == 0 {
            return false;
        }
        self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_live_atlas"),
            size: wgpu::Extent3d { width: 4096, height: 4096, depth_or_array_layers: pages },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let e1 = pollster::block_on(self.device.pop_error_scope());
        let e2 = pollster::block_on(self.device.pop_error_scope());
        if e1.is_some() || e2.is_some() {
            return false;
        }
        self.atlas = Some(Atlas { texture, view });
        self.pages = pages;
        self.slots.clear();
        self.free = (0..pages * PER_PAGE).rev().collect();
        self.used.clear();
        true
    }

    fn write_slot(&self, slot: u32, px: &[[u16; 4]]) {
        let Some(a) = &self.atlas else { return };
        if px.len() != 64 * 64 {
            return;
        }
        let origin = wgpu::Origin3d { x: (slot % 64) * 64, y: ((slot / 64) % 64) * 64, z: slot / PER_PAGE };
        // SAFETY: [u16; 4] без промежутков, длина среза 4096
        let bytes = unsafe { std::slice::from_raw_parts(px.as_ptr() as *const u8, px.len() * 8) };
        self.queue.write_texture(
            wgpu::ImageCopyTexture { texture: &a.texture, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
            bytes,
            wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(64 * 8), rows_per_image: None },
            wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        );
    }

    fn alloc_slot(&mut self) -> Option<u32> {
        if let Some(s) = self.free.pop() {
            return Some(s);
        }
        let victim = self.slots.iter().find(|(_, v)| v.last != self.frame && !self.used.contains(&v.slot)).map(|(k, _)| *k)?;
        let v = self.slots.remove(&victim)?;
        Some(v.slot)
    }

    /// Поднять плитку слоя в атлас, если её там ещё нет. `None` — у слоя нет этой плитки.
    pub(crate) fn ensure_tile(&mut self, uid: u64, key: Key, tile: Option<&paint_core::tile::Tile<[u16; 4]>>) -> Option<u32> {
        let tile = tile?;
        if let Some(s) = self.slots.get_mut(&(uid, key)) {
            s.last = self.frame;
            self.used.insert(s.slot);
            return Some(s.slot);
        }
        let slot = self.alloc_slot()?;
        self.write_slot(slot, &tile.0);
        self.slots.insert((uid, key), Slot { slot, last: self.frame });
        self.used.insert(slot);
        Some(slot)
    }

    /// Обновить плитку активного слоя (всегда перезаписать — она изменилась мазком).
    pub(crate) fn force_tile(&mut self, uid: u64, key: Key, tile: Option<&paint_core::tile::Tile<[u16; 4]>>) {
        match tile {
            Some(t) => {
                let slot = match self.slots.get(&(uid, key)) {
                    Some(s) => s.slot,
                    None => match self.alloc_slot() {
                        Some(s) => s,
                        None => return,
                    },
                };
                self.write_slot(slot, &t.0);
                self.slots.insert((uid, key), Slot { slot, last: self.frame });
                self.used.insert(slot);
            }
            None => {
                if let Some(s) = self.slots.remove(&(uid, key)) {
                    self.free.push(s.slot);
                    self.used.remove(&s.slot);
                }
            }
        }
    }

    /// Занять место в атласе под плитку без загрузки с процессора: содержимое приедет
    /// копированием из `view`-сляба видеопамяти штриха (`preview_copies`).
    pub(crate) fn ensure_preview_tile(&mut self, uid: u64, key: Key) -> Option<u32> {
        if let Some(s) = self.slots.get_mut(&(uid, key)) {
            s.last = self.frame;
            self.used.insert(s.slot);
            return Some(s.slot);
        }
        let slot = self.alloc_slot()?;
        self.slots.insert((uid, key), Slot { slot, last: self.frame });
        self.used.insert(slot);
        Some(slot)
    }

    pub(crate) fn set_preview_copies(&mut self, copies: Vec<(Key, u32)>) {
        self.preview_copies = copies;
    }

    pub(crate) fn step(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        self.used.clear();
    }

    pub(crate) fn set_params(&mut self, bg: [f32; 4], stack: &GpuStack<'_>, isolate: bool) {
        if let Some(luts) = stack.iter().find_map(|op| match op {
            GpuOp::Curves { luts } => Some(luts.clone()),
            _ => None,
        }) {
            if !self.curve_key.as_ref().is_some_and(|k| Arc::ptr_eq(k, &luts)) {
                let mut bytes = Vec::with_capacity(luts.lut.len() * 4);
                for q in luts.lut.iter() {
                    bytes.extend_from_slice(&(*q as u32).to_le_bytes());
                }
                self.queue.write_buffer(&self.curve_buf, 0, &bytes);
                self.curve_key = Some(luts);
            }
        }
        let bc = stack.iter().find_map(|op| match op {
            GpuOp::Brightness { brightness, contrast } => Some((*brightness, *contrast)),
            _ => None,
        });
        let (positive, ca, cb, ckk, cc) = if let Some((brightness, contrast)) = bc {
            if self.lut_key != Some((brightness, contrast)) {
                let lut = paint_core::document::brightness_lut(brightness, contrast);
                let mut bytes = Vec::with_capacity(32769 * 4);
                for q in lut.iter() {
                    bytes.extend_from_slice(&(*q as u32).to_le_bytes());
                }
                self.queue.write_buffer(&self.lut_buf, 0, &bytes);
                self.lut_key = Some((brightness, contrast));
            }
            let b = brightness as f64 * 0.01;
            let bb = b * b;
            let k = contrast as f64 * 0.01;
            let kk = if k >= 0.0 { k * k * 4.0 + 1.0 } else { k + 1.0 };
            let a = 1.0 + bb;
            let bcoef = if b >= 0.0 { bb } else { -2.0 * bb };
            let ccoef = 0.5 * (1.0 - kk);
            ((b >= 0.0) as u32, a as f32, bcoef as f32, kk as f32, ccoef as f32)
        } else {
            (0, 0.0, 0.0, 1.0, 0.0)
        };
        let mut params = Vec::with_capacity(64);
        for v in bg {
            params.extend_from_slice(&v.to_le_bytes());
        }
        params.extend_from_slice(&(1.0 / paint_core::pixel::ONE as f32).to_le_bytes());
        params.extend_from_slice(&self.pages.to_le_bytes());
        params.extend_from_slice(&(isolate as u32).to_le_bytes());
        params.extend_from_slice(&positive.to_le_bytes());
        params.extend_from_slice(&0u32.to_le_bytes());
        params.extend_from_slice(&0u32.to_le_bytes());
        params.extend_from_slice(&0u32.to_le_bytes());
        params.extend_from_slice(&0u32.to_le_bytes());
        for v in [ca, cb, ckk, cc] {
            params.extend_from_slice(&v.to_le_bytes());
        }
        if params.len() == 64 {
            self.params.copy_from_slice(&params);
        }
    }

    pub(crate) fn new_display_tile(&self, pixels: &[egui::Color32], options: egui::TextureOptions) -> Option<GpuTileTex> {
        if pixels.len() != (DT * DT) as usize {
            return None;
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_live_display"),
            size: wgpu::Extent3d { width: DT, height: DT, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
        });
        let render_view = texture.create_view(&wgpu::TextureViewDescriptor { format: Some(wgpu::TextureFormat::Rgba8Unorm), ..Default::default() });
        let srgb_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        // SAFETY: Color32 — 4 байта без промежутков
        let bytes = unsafe { std::slice::from_raw_parts(pixels.as_ptr() as *const u8, pixels.len() * 4) };
        self.queue.write_texture(
            wgpu::ImageCopyTexture { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bytes,
            wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(DT * 4), rows_per_image: None },
            wgpu::Extent3d { width: DT, height: DT, depth_or_array_layers: 1 },
        );
        let filt = |f: egui::TextureFilter| match f {
            egui::TextureFilter::Nearest => wgpu::FilterMode::Nearest,
            _ => wgpu::FilterMode::Linear,
        };
        let wrap = |w: egui::TextureWrapMode| match w {
            egui::TextureWrapMode::Repeat => wgpu::AddressMode::Repeat,
            egui::TextureWrapMode::MirroredRepeat => wgpu::AddressMode::MirrorRepeat,
            _ => wgpu::AddressMode::ClampToEdge,
        };
        let sampler = wgpu::SamplerDescriptor {
            label: Some("gpu_live_tile"),
            address_mode_u: wrap(options.wrap_mode),
            address_mode_v: wrap(options.wrap_mode),
            address_mode_w: wrap(options.wrap_mode),
            mag_filter: filt(options.magnification),
            min_filter: filt(options.minification),
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        };
        let id = self.renderer.write().register_native_texture_with_sampler_options(&self.device, &srgb_view, sampler);
        Some(GpuTileTex { id, inner: Arc::new(GpuTileInner { texture, render_view }), renderer: self.renderer.clone(), options })
    }

    pub(crate) fn submit(&mut self, entries: Vec<[u32; 4]>, instances: Vec<[u32; 8]>, passes: Vec<(Arc<GpuTileInner>, usize, usize)>) -> bool {
        if passes.is_empty() {
            self.pending = None;
            self.preview_copies.clear();
            return false;
        }
        self.pending = Some(Pending {
            entries,
            instances,
            passes: passes.into_iter().map(|(target, start, count)| PendingPass { target, start, count }).collect(),
        });
        true
    }

    fn ensure_buf<'a>(device: &wgpu::Device, slot: &'a mut Option<wgpu::Buffer>, size: u64, usage: wgpu::BufferUsages, label: &str) -> &'a wgpu::Buffer {
        let need_new = match slot {
            Some(b) => b.size() < size,
            None => true,
        };
        if need_new {
            *slot = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size.max(64),
                usage,
                mapped_at_creation: false,
            }));
        }
        slot.as_ref().unwrap()
    }

    fn prepare(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let Some(job) = self.pending.take() else {
            self.preview_copies.clear();
            return;
        };
        let copies = std::mem::take(&mut self.preview_copies);
        let Some(atlas) = &self.atlas else { return };
        if job.passes.is_empty() {
            return;
        }
        if !copies.is_empty() {
            let _ = crate::gpu_tip::copy_vram_views_to_atlas(&copies, &atlas.texture, encoder);
        }
        let cast4 = |v: &[[u32; 4]]| -> Vec<u8> { v.iter().flatten().flat_map(|x| x.to_le_bytes()).collect() };
        let cast8 = |v: &[[u32; 8]]| -> Vec<u8> { v.iter().flatten().flat_map(|x| x.to_le_bytes()).collect() };
        let entry_bytes = if job.entries.is_empty() { vec![0u8; 16] } else { cast4(&job.entries) };
        let inst_bytes = cast8(&job.instances);
        let eb = Self::ensure_buf(&self.device, &mut self.entry_buf, entry_bytes.len() as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_entries").clone();
        let ib = Self::ensure_buf(&self.device, &mut self.inst_buf, inst_bytes.len() as u64, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, "gpu_live_inst").clone();
        let ub = Self::ensure_buf(&self.device, &mut self.uniform_buf, 64, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, "gpu_live_params").clone();
        self.queue.write_buffer(&eb, 0, &entry_bytes);
        self.queue.write_buffer(&ib, 0, &inst_bytes);
        self.queue.write_buffer(&ub, 0, &self.params);
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_live"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&atlas.view) },
                wgpu::BindGroupEntry { binding: 1, resource: eb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: ub.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: self.lut_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: self.curve_buf.as_entire_binding() },
            ],
        });
        for pass in &job.passes {
            if pass.count == 0 {
                continue;
            }
            let begin = pass.start as u64 * 32;
            let end = (pass.start + pass.count) as u64 * 32;
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gpu_live_tile"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &pass.target.render_view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rp.set_pipeline(&self.pipeline);
            rp.set_bind_group(0, &bind, &[]);
            rp.set_vertex_buffer(0, ib.slice(begin..end));
            rp.draw(0..6, 0..pass.count as u32);
        }
    }
}

/// Публичные операции для UI-потока (вся работа с состоянием — под мьютексом, без удержания
/// на время отрисовки).
pub(crate) fn step_begin(st: &mut GpuState, total_tiles: usize, layers: usize) -> bool {
    if !st.ensure_atlas(total_tiles, layers) {
        return false;
    }
    st.step();
    true
}

pub(crate) fn upload_force(st: &mut GpuState, uid: u64, key: Key, tile: Option<&paint_core::tile::Tile<[u16; 4]>>) {
    st.force_tile(uid, key, tile);
}

pub(crate) fn ensure_slot(st: &mut GpuState, uid: u64, key: Key, tile: Option<&paint_core::tile::Tile<[u16; 4]>>) -> Option<u32> {
    st.ensure_tile(uid, key, tile)
}

pub(crate) fn set_params(st: &mut GpuState, bg: [f32; 4], stack: &GpuStack<'_>, isolate: bool) {
    st.set_params(bg, stack, isolate);
}

pub(crate) fn make_display_tile(st: &GpuState, pixels: &[egui::Color32], options: egui::TextureOptions) -> Option<GpuTileTex> {
    st.new_display_tile(pixels, options)
}

pub(crate) fn submit(st: &mut GpuState, entries: Vec<[u32; 4]>, instances: Vec<[u32; 8]>, passes: Vec<(Arc<GpuTileInner>, usize, usize)>) {
    st.submit(entries, instances, passes);
}

/// Кадр callback'а egui-wgpu: команды рисуются в общий encoder до основного прохода egui.
struct LiveCallback;

impl egui_wgpu::CallbackTrait for LiveCallback {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        egui_encoder: &mut wgpu::CommandEncoder,
        _callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let mut g = state_cell().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = g.as_mut() {
            st.prepare(egui_encoder);
        }
        Vec::new()
    }

    fn paint(&self, _info: egui::PaintCallbackInfo, _render_pass: &mut wgpu::RenderPass<'static>, _callback_resources: &egui_wgpu::CallbackResources) {}
}

pub(crate) fn callback_shape() -> egui::Shape {
    egui::Shape::Callback(egui_wgpu::Callback::new_paint_callback(egui::Rect::EVERYTHING, LiveCallback))
}

/// Собрать один экземпляр отрисовки кусочка плитки: (начало, число записей, ox, oy, cs, level, 0, 0).
pub(crate) fn instance(start: usize, count: usize, ox: i32, oy: i32, level: u32) -> [u32; 8] {
    let cs = TILE >> level;
    [start as u32, count as u32, ox.max(0) as u32, oy.max(0) as u32, cs as u32, level, 0, 0]
}

/// Нарисовать плитку документа `key` в экранную плитку `dk` (для сборки задания).
pub(crate) fn key_origin(key: Key, dk: (i32, i32), level: u32) -> (i32, i32) {
    let span = (DT << level) as i32;
    let tile = TILE as i32;
    (key.0 * tile - dk.0 * span >> level, key.1 * tile - dk.1 * span >> level)
}

pub(crate) fn doc_tile_count(doc: &Document) -> usize {
    let tw = (doc.width as i32 + TILE as i32 - 1) / TILE as i32;
    let th = (doc.height as i32 + TILE as i32 - 1) / TILE as i32;
    (tw.max(0) as usize) * (th.max(0) as usize)
}

pub(crate) fn clear_pending(st: &mut GpuState) {
    st.pending = None;
}

// Небольшая обёртка для типов, которые нужны main.rs без публичных потрохов состояния.
pub(crate) fn with_state<R>(f: impl FnOnce(&mut GpuState) -> R) -> Option<R> {
    let mut g = state_cell().lock().unwrap_or_else(|e| e.into_inner());
    g.as_mut().map(f)
}

pub(crate) fn upload_render_targets(renderer: &Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>>) -> &Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>> {
    renderer
}

pub(crate) fn debug_upload_stats(st: &GpuState) -> (usize, u32) {
    (st.slots.len(), st.pages)
}

pub(crate) fn layer_ops_uid(op: &GpuOp<'_>) -> Option<u64> {
    match op {
        GpuOp::Layer(l, _, _) => Some(l.uid),
        _ => None,
    }
}

pub(crate) fn layer_has_key(op: &GpuOp<'_>, key: Key) -> bool {
    match op {
        GpuOp::Layer(l, _, _) => l.pixels.tiles.contains_key(&key),
        _ => false,
    }
}

pub(crate) fn layer_tile<'a>(doc: &'a Document, path: &[usize], key: Key) -> Option<&'a paint_core::tile::Tile<[u16; 4]>> {
    doc.layer(path)?.pixels.tiles.get(&key)
}

pub(crate) fn find_layer_key<'a>(op: &'a GpuOp<'a>, key: Key) -> Option<&'a paint_core::tile::Tile<[u16; 4]>> {
    match op {
        GpuOp::Layer(l, _, _) => l.pixels.tiles.get(&key),
        _ => None,
    }
}

pub(crate) fn op_entry(op: &GpuOp<'_>, slot: Option<u32>) -> Option<[u32; 4]> {
    match op {
        GpuOp::Layer(_, mode, oper) => slot.map(|slot| [slot, *mode, oper.to_bits(), 0]),
        GpuOp::Brightness { .. } => Some([u32::MAX, 0, 1.0f32.to_bits(), 0]),
        GpuOp::Curves { .. } => Some([u32::MAX - 1, 0, 1.0f32.to_bits(), 0]),
    }
}

pub(crate) fn state_ensure_atlas_for_doc(st: &mut GpuState, doc: &Document, layers: usize) -> bool {
    st.ensure_atlas(doc_tile_count(doc), layers)
}

pub(crate) fn state_step_clear_used(st: &mut GpuState) {
    st.step();
}

pub(crate) fn state_new_display_tile(pixels: &[egui::Color32], options: egui::TextureOptions) -> Option<GpuTileTex> {
    with_state(|st| st.new_display_tile(pixels, options)).flatten()
}