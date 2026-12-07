//! «Влажный край» (湿边) на видеокарте: композитный проход C3 V1 (watercolor) по плиткам
//! незавершённого штриха смешивающей кисти — для показа в реальном времени, пока перо ещё
//! не поднято. Формулы — тот же `wetedge.rs`/`layer::wet_preview_tile`, перенесённые в WGSL
//! один в один: край распознаётся по четырём соседям на `d = 3 + 2 × (ширина × 0,7)`.
//!
//! Работа идёт без ожидания: кадр отправляет плитки в вычислительный проход, а готовый
//! результат забирается следующим кадром (`take`). Так чтение с видеокарты не держит кадр;
//! на процессоре остаётся только запасной путь, если устройства нет.

use eframe::wgpu;
use paint_core::pixel::Px;
use paint_core::tile::{Key, Tile, TILE, TILE_LEN};
use paint_core::wetedge::WetEdge;
use std::sync::{mpsc, Arc, Mutex, OnceLock};

/// Вход одной плитки: краска мазка (как в слое), слой до мазка, покрытие с запасом
/// `TILE + 2r` (четыре соседа C3 V1), выделение.
pub struct Job {
    pub key: Key,
    pub pigment: Tile<Px>,
    pub base: Option<Tile<Px>>,
    /// Окно покрытия `(TILE + 2r)²`: соседние плитки входят в него, поэтому шов не даёт
    /// ложного края. Середина — центр плитки.
    pub cov: Vec<u16>,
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
// Окно покрытия каждой плитки: side² значений, подряд по плиткам.
@group(0) @binding(3) var<storage, read> halo: array<u32>;

const ONE: f32 = 32768.0;
const TILE: i32 = 64;
const TILE_LEN: i32 = 4096;

// ProCraft `pooled_over` (blend.wgsl): 1 - |sin(4,5c)/(4,5c)| поверх c.
fn pooled_over(c: f32) -> f32 {
    let cc = max(c, 0.0);
    let x = 4.5 * cc;
    if (x < 0.5) {
        let x2 = x * x;
        return 4.5 * x * (1.0 / 6.0 - x2 / 120.0 + x2 * x2 / 5040.0);
    }
    return (1.0 - abs(sin(x) / x)) / max(cc, 1e-6);
}

// RGB → HSL (как weFilterColor в C3)
fn rgb_to_hsl(c: vec3<f32>) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    let l = 0.5 * (mx + mn);
    let d = mx - mn;
    if (abs(d) < 1e-6) { return vec3<f32>(0.0, 0.0, clamp(l, 0.0, 1.0)); }
    var s: f32;
    if (l > 0.5) { s = d / (2.0 - mx - mn); } else { s = d / (mx + mn); }
    var h: f32;
    if (mx == c.r) { h = (c.g - c.b) / d; if (c.g < c.b) { h = h + 6.0; } }
    else if (mx == c.g) { h = (c.b - c.r) / d + 2.0; }
    else { h = (c.r - c.g) / d + 4.0; }
    return vec3<f32>(clamp(h / 6.0, 0.0, 1.0), clamp(s, 0.0, 1.0), clamp(l, 0.0, 1.0));
}

fn hue_channel(p: f32, q: f32, t0: f32) -> f32 {
    let t = t0 - floor(t0);
    if (t < 1.0 / 6.0) { return p + (q - p) * 6.0 * t; }
    if (t < 0.5) { return q; }
    if (t < 2.0 / 3.0) { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
    return p;
}

fn hsl_to_rgb(hsl: vec3<f32>) -> vec3<f32> {
    let h = hsl.x - floor(hsl.x);
    let s = clamp(hsl.y, 0.0, 1.0);
    let l = clamp(hsl.z, 0.0, 1.0);
    if (s <= 1e-6) { return vec3<f32>(l, l, l); }
    var q: f32;
    if (l < 0.5) { q = l * (1.0 + s); } else { q = l + s - l * s; }
    let p = 2.0 * l - q;
    return vec3<f32>(
        clamp(hue_channel(p, q, h + 1.0 / 3.0), 0.0, 1.0),
        clamp(hue_channel(p, q, h), 0.0, 1.0),
        clamp(hue_channel(p, q, h - 1.0 / 3.0), 0.0, 1.0));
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
    // по умолчанию — краска как есть
    out[i * 2u] = inp[o];
    out[i * 2u + 1u] = inp[o + 1u];
    if (sel == 0u) { return; }
    let a = cov;
    if (a <= 0.0001) { return; }
    if (pig.a <= 0.0) { return; }
    // ProCraft `stroke_pixel`: четыре соседа на фиксированных d = 3
    let r = i32(p.d.w);
    let side = i32(p.d.z);
    let j = i32(i / u32(TILE_LEN));
    let lx = i32(i % u32(TILE));
    let ly = i32((i / u32(TILE)) % u32(TILE));
    let px = lx + r;
    let py = ly + r;
    let off = j * side * side;
    let around = 0.25 * (
        f32(halo[off + py * side + px + r]) + f32(halo[off + py * side + px - r]) +
        f32(halo[off + (py + r) * side + px]) + f32(halo[off + (py - r) * side + px])) / ONE;
    let edge = clamp((a - around) * 2.0, 0.0, 1.0);
    let paint = pig.rgb / pig.a;
    // ProCraft-пул внутри + возврат плотности на распознанной кромке (полоса шириной d)
    let wet01 = clamp(p.a.y, 0.0, 1.0);
    let pool_base = a * ((1.0 - wet01) + wet01 * pooled_over(a));
    let rim = min(a * (1.0 + 3.0 * wet01), 1.0);
    let out_a = min(pool_base + edge * (rim - pool_base), 1.0);
    // как процессорный проход: без изменения альфы и без края пиксель остаётся прежним
    if (abs(out_a - a) < 0.002 && edge < 0.002) { return; }
    // цвет кромки — C3 weFilterColor: темнее/насыщеннее, тон слоя под мазком
    var out_paint = paint;
    let dark = clamp(p.b.x, 0.0, 1.0);
    let sat = clamp(p.b.y, 0.0, 1.0);
    if (edge > 0.002 && wet01 > 0.0001 && (dark > 0.0 || sat > 0.0)) {
        var c = paint;
        if (base.a > 0.002) { c = clamp(base.rgb / base.a, vec3<f32>(0.0), vec3<f32>(1.0)); }
        let hsl = rgb_to_hsl(c);
        let tone = hsl_to_rgb(vec3<f32>(hsl.x, clamp(hsl.y + sat * 2.0, 0.0, 1.0), clamp(hsl.z - dark * 2.0, 0.0, 1.0)));
        let eff = clamp(edge * min(wet01 * 2.0, 1.0), 0.0, 1.0);
        out_paint = min(paint + (tone - paint) * eff, paint);
    }
    let out_alpha = clamp(out_a + base.a * (1.0 - out_a), 0.0, 1.0);
    let rgb = out_paint * out_a + base.rgb * (1.0 - out_a);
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

/// Окно покрытия вокруг плитки `key` для GPU: `TILE + 2r` с соседними плитками.
pub fn coverage_window(cov: &paint_core::tile::MaskMap, key: Key, r: i32) -> Vec<u16> {
    paint_core::layer::coverage_pad(cov, key, r)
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
                    wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None }, count: None },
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
    pub fn submit(&self, jobs: &[Job], wet: &WetEdge) -> Submit {
        use wgpu::util::DeviceExt;
        if jobs.is_empty() {
            return Submit::Failed;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.pending.is_some() {
            return Submit::Busy;
        }
        let r = wet.edge_distance();
        let side = (TILE + 2 * r) as usize;
        let win = side * side;
        if jobs.iter().any(|j| j.cov.len() != win) {
            return Submit::Failed;
        }
        let n = jobs.len();
        let pixels = n * TILE_LEN;
        let in_bytes = pixels * 7 * 4;
        let out_bytes = pixels * 2 * 4;
        let halo_bytes = n * win * 4;
        let limits = self.device.limits();
        if in_bytes as u64 > limits.max_storage_buffer_binding_size as u64
            || out_bytes as u64 > limits.max_storage_buffer_binding_size as u64
            || halo_bytes as u64 > limits.max_storage_buffer_binding_size as u64
        {
            return Submit::Failed;
        }
        let mut inp = Vec::<u32>::with_capacity(pixels * 7);
        let mut halo = Vec::<u32>::with_capacity(n * win);
        for job in jobs {
            for i in 0..TILE_LEN {
                let p = job.pigment.0[i];
                let b = job.base.as_ref().map_or([0u16; 4], |t| t.0[i]);
                let sel = job.sel.as_ref().map_or(0xFFFF_FFFF, |t| t.0[i] as u32);
                let lx = i % TILE as usize;
                let ly = i / TILE as usize;
                let center = job.cov[(ly + r as usize) * side + lx + r as usize];
                inp.push(u32::from(p[0]) | (u32::from(p[1]) << 16));
                inp.push(u32::from(p[2]) | (u32::from(p[3]) << 16));
                inp.push(u32::from(b[0]) | (u32::from(b[1]) << 16));
                inp.push(u32::from(b[2]) | (u32::from(b[3]) << 16));
                inp.push(u32::from(center));
                inp.push(sel);
                inp.push(if job.base.is_some() { 1 } else { 0 });
            }
            halo.extend(job.cov.iter().map(|v| u32::from(*v)));
        }
        let mut bytes_p = Vec::with_capacity(64);
        for v in [wet.width, wet.strength, wet.softness, 0.0, wet.darken, wet.saturation, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] {
            bytes_p.extend_from_slice(&v.to_le_bytes());
        }
        for v in [if wet.solid { 1u32 } else { 0 }, pixels as u32, side as u32, r as u32] {
            bytes_p.extend_from_slice(&v.to_le_bytes());
        }
        let inp_bytes: Vec<u8> = inp.iter().flat_map(|v| v.to_le_bytes()).collect();
        let halo_vec: Vec<u8> = halo.iter().flat_map(|v| v.to_le_bytes()).collect();
        let inbuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_wet"), contents: &inp_bytes, usage: wgpu::BufferUsages::STORAGE });
        let hbuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_wet"), contents: &halo_vec, usage: wgpu::BufferUsages::STORAGE });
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
                wgpu::BindGroupEntry { binding: 3, resource: hbuf.as_entire_binding() },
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
