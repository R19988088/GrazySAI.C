//! «Влажный край» (湿边) на видеокарте: композитный проход C3 V1 (watercolor) по плиткам
//! незавершённого штриха смешивающей кисти — для показа в реальном времени, пока перо ещё
//! не поднято. Формулы — тот же `wetedge.rs`/`layer::wet_preview_tile`, перенесённые в WGSL
//! один в один.
//!
//! Работа идёт без ожидания: кадр отправляет плитки в вычислительный проход, а готовый
//! результат забирается следующим кадром (`take`). Так чтение с видеокарты не держит кадр;
//! на процессоре остаётся только запасной путь, если устройства нет.

use eframe::wgpu;
use paint_core::pixel::Px;
use paint_core::tile::{Key, Tile, TILE_LEN};
use paint_core::wetedge::WetEdge;
use std::sync::{mpsc, Arc, Mutex, OnceLock};

/// Вход одной плитки: краска мазка (как в слое), слой до мазка, покрытие силуэта, выделение.
pub struct Job {
    pub key: Key,
    pub pigment: Tile<Px>,
    pub base: Option<Tile<Px>>,
    pub cov: Tile<u16>,
    pub sel: Option<Tile<u16>>,
}

/// Итог отправки: считать на процессоре (`Failed`), подождать (`Busy`) или результат придёт
/// следующим кадром (`Submitted`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Submit {
    Submitted,
    Busy,
    Failed,
}

const SHADER: &str = r#"
struct P { a: vec4<f32>, b: vec4<f32>, c: vec4<f32>, d: vec4<u32> };
@group(0) @binding(0) var<storage, read> inp: array<u32>;
@group(0) @binding(1) var<storage, read_write> out: array<u32>;
@group(0) @binding(2) var<uniform> p: P;

const ONE: f32 = 32768.0;

fn smoothstep01(e0: f32, e1: f32, x: f32) -> f32 {
    if (abs(e1 - e0) < 1e-9) { if (x < e0) { return 0.0; } return 1.0; }
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}
fn continuous01(v: f32) -> f32 {
    if (v <= 0.75) { return v; }
    return 1.0 - 0.25 / (1.0 + 4.0 * (v - 0.75));
}
fn strength01(s0: f32) -> f32 {
    let s = clamp(s0, 0.0, 2.8);
    let gate = smoothstep01(0.3, 0.7, s);
    return continuous01(s * (0.6 + 0.4 * gate));
}
fn width01(w: f32) -> f32 { return continuous01(clamp(w, 0.0, 5.0)); }
fn lift_max(w: f32) -> f32 { let t = width01(w); return 0.40 + (0.70 - 0.40) * t; }
fn color_mask(a0: f32, w: f32) -> f32 {
    let a = clamp(a0, 0.0, 1.0);
    let t = width01(w);
    let hi = 0.04 + (0.12 - 0.04) * t;
    let lo = 0.45 + (0.72 - 0.45) * t;
    let hi2 = 0.78 + (0.96 - 0.78) * t;
    return clamp(smoothstep01(0.008, hi, a) * (1.0 - smoothstep01(lo, hi2, a)), 0.0, 1.0);
}
fn softness_mask(a0: f32, w: f32) -> f32 {
    let a = clamp(a0, 0.0, 1.0);
    let t = width01(w);
    let hi = 0.03 + (0.10 - 0.03) * t;
    let lo = 0.24 + (0.42 - 0.24) * t;
    let hi2 = 0.42 + (0.68 - 0.42) * t;
    return clamp(smoothstep01(0.008, hi, a) * (1.0 - smoothstep01(lo, hi2, a)), 0.0, 1.0);
}
fn rgb_to_hsl(rgb: vec3<f32>) -> vec3<f32> {
    let maxc = max(rgb.r, max(rgb.g, rgb.b));
    let minc = min(rgb.r, min(rgb.g, rgb.b));
    let l = (maxc + minc) * 0.5;
    let d = maxc - minc;
    if (abs(d) < 1e-6) { return vec3<f32>(0.0, 0.0, l); }
    var s = d / (maxc + minc);
    if (l > 0.5) { s = d / (2.0 - maxc - minc); }
    var h = 0.0;
    if (maxc == rgb.r) {
        h = (rgb.g - rgb.b) / d;
        if (rgb.g < rgb.b) { h = h + 6.0; }
    } else if (maxc == rgb.g) {
        h = (rgb.b - rgb.r) / d + 2.0;
    } else {
        h = (rgb.r - rgb.g) / d + 4.0;
    }
    return vec3<f32>(clamp(h / 6.0, 0.0, 1.0), clamp(s, 0.0, 1.0), clamp(l, 0.0, 1.0));
}
fn hue_channel(p0: f32, q: f32, t0: f32) -> f32 {
    var t = t0 - floor(t0);
    if (t < 1.0 / 6.0) { return p0 + (q - p0) * 6.0 * t; }
    if (t < 0.5) { return q; }
    if (t < 2.0 / 3.0) { return p0 + (q - p0) * (2.0 / 3.0 - t) * 6.0; }
    return p0;
}
fn hsl_to_rgb(hsl: vec3<f32>) -> vec3<f32> {
    let h = hsl.x - floor(hsl.x);
    let s = clamp(hsl.y, 0.0, 1.0);
    let l = clamp(hsl.z, 0.0, 1.0);
    if (s <= 1e-6) { return vec3<f32>(l, l, l); }
    var q = l + s - l * s;
    if (l < 0.5) { q = l * (1.0 + s); }
    let p2 = 2.0 * l - q;
    return vec3<f32>(
        clamp(hue_channel(p2, q, h + 1.0 / 3.0), 0.0, 1.0),
        clamp(hue_channel(p2, q, h), 0.0, 1.0),
        clamp(hue_channel(p2, q, h - 1.0 / 3.0), 0.0, 1.0));
}

@compute @workgroup_size(256, 1, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if (i >= p.d.y) { return; }
    let o = i * 7u;
    // pigment: предумноженные RGBA по 16 бит, упакованы в 2 u32
    let pig = vec4<f32>(
        f32(inp[o] & 65535u), f32(inp[o] >> 16u),
        f32(inp[o + 1u] & 65535u), f32(inp[o + 1u] >> 16u)) / ONE;
    let base = vec4<f32>(
        f32(inp[o + 2u] & 65535u), f32(inp[o + 2u] >> 16u),
        f32(inp[o + 3u] & 65535u), f32(inp[o + 3u] >> 16u)) / ONE;
    let cov = f32(inp[o + 4u]) / ONE;
    let sel = inp[o + 5u];
    let flags = inp[o + 6u];
    // по умолчанию — краска как есть
    out[i * 2u] = inp[o];
    out[i * 2u + 1u] = inp[o + 1u];
    if (sel == 0u) { return; }
    if (cov <= 0.0005 || cov >= 0.999) { return; }
    if (pig.a <= 0.0) { return; }
    let paint = pig.rgb / pig.a;
    var base_rgb = vec3<f32>(0.0);
    var base_a = 0.0;
    if ((flags & 1u) != 0u && base.a > 1e-5) {
        base_rgb = base.rgb / base.a;
        base_a = base.a;
    } else if (p.b.y > 0.5) {
        base_rgb = vec3<f32>(p.b.z, p.b.w, p.c.x);
        base_a = 1.0;
    } else {
        return;
    }
    let strength = strength01(p.a.y * 1.4);
    let width = p.a.x * 0.7;
    let edge = color_mask(cov, width);
    let soft = softness_mask(cov, width);
    let lift = strength * lift_max(width) * edge;
    let wet = 1.0 - pow(1.0 - cov, 1.0 + 3.0 * lift);
    let transparency = clamp(p.a.z * soft * 0.75, 0.0, 1.0);
    let filtered = clamp(wet * (1.0 - transparency), 0.0, 1.0);
    var out_a = max(cov, filtered);
    if (p.d.x != 0u) { out_a = filtered; }
    if (abs(out_a - cov) < 0.002 && edge < 0.002) { return; }
    var tinted = paint;
    let effect = strength * clamp(edge, 0.0, 1.0) * base_a;
    if (effect > 0.0001 && base_a > 0.0001) {
        let c = clamp(base_rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        let hsl = rgb_to_hsl(c);
        let max_sat = 0.27 + clamp(p.b.x * 2.0, 0.0, 2.0);
        let max_drop = 0.45 + clamp(p.a.w * 2.0, 0.0, 2.0);
        let tone = hsl_to_rgb(vec3<f32>(hsl.x, clamp(hsl.y + max_sat, 0.0, 1.0), clamp(hsl.z - max_drop, 0.0, 1.0)));
        let e = clamp(effect, 0.0, 1.0);
        tinted = vec3<f32>(paint.x + (tone.x - paint.x) * e, paint.y + (tone.y - paint.y) * e, paint.z + (tone.z - paint.z) * e);
        tinted = min(tinted, paint);
    }
    let out_alpha = clamp(out_a + base.a * (1.0 - out_a), 0.0, 1.0);
    let rgb = tinted * out_a + base.rgb * (1.0 - out_a);
    let aq = floor(clamp(out_alpha, 0.0, 1.0) * ONE + 0.5);
    let r8 = min(floor(clamp(rgb.r, 0.0, 1.0) * ONE + 0.5), aq);
    let g8 = min(floor(clamp(rgb.g, 0.0, 1.0) * ONE + 0.5), aq);
    let b8 = min(floor(clamp(rgb.b, 0.0, 1.0) * ONE + 0.5), aq);
    out[i * 2u] = u32(r8) | (u32(g8) << 16u);
    out[i * 2u + 1u] = u32(b8) | (u32(aq) << 16u);
}
"#;

struct Pending {
    read: wgpu::Buffer,
    keys: Vec<Key>,
    rx: mpsc::Receiver<bool>,
    created: std::time::Instant,
}

#[derive(Default)]
struct State {
    pending: Option<Pending>,
}

#[derive(Clone)]
pub struct Gpu {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    state: Arc<Mutex<State>>,
}

static CURRENT: Mutex<Option<Gpu>> = Mutex::new(None);

pub fn set_current(device: &Arc<wgpu::Device>, queue: &Arc<wgpu::Queue>) {
    let mut g = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() && std::env::var("PAINT_WET_GPU").as_deref() != Ok("off") {
        *g = Some(Gpu { device: device.clone(), queue: queue.clone(), pipeline: Arc::default(), state: Arc::default() });
    }
}

pub fn current() -> Option<Gpu> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

impl Gpu {
    fn pipeline(&self) -> &wgpu::ComputePipeline {
        self.pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("gpu_wet"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_wet"),
                entries: &[
                    wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None }, count: None },
                    wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None }, count: None },
                    wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("gpu_wet"), bind_group_layouts: &[&layout], push_constant_ranges: &[] });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("gpu_wet"),
                layout: Some(&pl),
                module: &module,
                entry_point: "main",
                compilation_options: Default::default(),
                cache: None,
            })
        })
    }

    /// Отправить плитки на видеокарту, не дожидаясь результата. Результат забирает [`Gpu::take`].
    pub fn submit(&self, jobs: &[Job], wet: &WetEdge, bg: Option<[u8; 3]>) -> Submit {
        use wgpu::util::DeviceExt;
        if jobs.is_empty() {
            return Submit::Failed;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.pending.is_some() {
            return Submit::Busy;
        }
        let n = jobs.len();
        let pixels = n * TILE_LEN;
        let in_bytes = pixels * 7 * 4;
        let out_bytes = pixels * 2 * 4;
        let limits = self.device.limits();
        if in_bytes as u64 > limits.max_storage_buffer_binding_size as u64 || out_bytes as u64 > limits.max_storage_buffer_binding_size as u64 {
            return Submit::Failed;
        }
        let mut inp = Vec::<u32>::with_capacity(pixels * 7);
        for job in jobs {
            for i in 0..TILE_LEN {
                let p = job.pigment.0[i];
                let b = job.base.as_ref().map_or([0u16; 4], |t| t.0[i]);
                let sel = job.sel.as_ref().map_or(0xFFFF_FFFF, |t| t.0[i] as u32);
                inp.push(u32::from(p[0]) | (u32::from(p[1]) << 16));
                inp.push(u32::from(p[2]) | (u32::from(p[3]) << 16));
                inp.push(u32::from(b[0]) | (u32::from(b[1]) << 16));
                inp.push(u32::from(b[2]) | (u32::from(b[3]) << 16));
                inp.push(u32::from(job.cov.0[i]));
                inp.push(sel);
                inp.push(if job.base.is_some() { 1 } else { 0 });
            }
        }
        let mut bytes_p = Vec::with_capacity(64);
        let bgc = bg.map_or([0.0f32; 3], |c| [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0]);
        for v in [wet.width, wet.strength, wet.softness, wet.darken, wet.saturation, if bg.is_some() { 1.0 } else { 0.0 }, bgc[0], bgc[1], bgc[2], 0.0, 0.0, 0.0] {
            bytes_p.extend_from_slice(&v.to_le_bytes());
        }
        for v in [if wet.solid { 1u32 } else { 0 }, pixels as u32, 0, 0] {
            bytes_p.extend_from_slice(&v.to_le_bytes());
        }
        let inp_bytes: Vec<u8> = inp.iter().flat_map(|v| v.to_le_bytes()).collect();
        let inbuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_wet"), contents: &inp_bytes, usage: wgpu::BufferUsages::STORAGE });
        let outbuf = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("gpu_wet"), size: out_bytes as u64, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false });
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_wet"), contents: &bytes_p, usage: wgpu::BufferUsages::UNIFORM });
        let pipeline = self.pipeline();
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_wet"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: inbuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: outbuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: ubuf.as_entire_binding() },
            ],
        });
        let read = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("gpu_wet"), size: out_bytes as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((pixels as u32).div_ceil(256), 1, 1);
        }
        enc.copy_buffer_to_buffer(&outbuf, 0, &read, 0, out_bytes as u64);
        self.queue.submit(Some(enc.finish()));
        let slice = read.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        drop(slice);
        st.pending = Some(Pending { read, keys: jobs.iter().map(|j| j.key).collect(), rx, created: std::time::Instant::now() });
        Submit::Submitted
    }

    /// Готовые плитки с «влажным краем» (или `None`, если ещё не готово/сбой).
    pub fn take(&self) -> Option<Vec<(Key, Tile<Px>)>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let p = st.pending.as_mut()?;
        self.device.poll(wgpu::Maintain::Poll);
        if p.created.elapsed() > std::time::Duration::from_millis(500) {
            st.pending = None;
            return None;
        }
        match p.rx.try_recv() {
            Ok(true) => {
                let bytes = (p.keys.len() * TILE_LEN * 8) as u64;
                let slice = p.read.slice(..bytes);
                let data = slice.get_mapped_range();
                let mut out = Vec::with_capacity(p.keys.len());
                for (t, key) in p.keys.iter().enumerate() {
                    let mut tile = vec![[0u16; 4]; TILE_LEN].into_boxed_slice();
                    for i in 0..TILE_LEN {
                        let o = (t * TILE_LEN + i) * 8;
                        let lo = u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
                        let hi = u32::from_le_bytes([data[o + 4], data[o + 5], data[o + 6], data[o + 7]]);
                        tile[i] = [(lo & 0xFFFF) as u16, (lo >> 16) as u16, (hi & 0xFFFF) as u16, (hi >> 16) as u16];
                    }
                    out.push((*key, Tile(tile)));
                }
                drop(data);
                p.read.unmap();
                st.pending = None;
                Some(out)
            }
            Ok(false) | Err(mpsc::TryRecvError::Disconnected) => {
                st.pending = None;
                None
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}
