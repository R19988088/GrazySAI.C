//! Поле «线条强化» на видеокарте (только показ). Ядро — 1077 смещений на пиксель:
//! на процессоре плитка стоит ~10 мс, при штрихе это видимая задержка. Шейдер считает
//! то же поле (те же веса и та же формула), поэтому картинка совпадает с процессорной
//! в пределах точности f32.
//!
//! `paint-core` не зависит от wgpu: он зовёт [`LineArtFieldGpu`], реализацию ставит окно
//! через `paint_core::document::set_line_art_field_gpu`. Любая неудача — `None`, считает
//! процессор. Сведение в файл всегда считает процессор.

use eframe::wgpu;
use paint_core::document::LineArtFieldGpu;
use std::sync::{Arc, Mutex};

const CHROMA_SHADER: &str = r#"
struct C {
    meta: vec4<u32>,    // pw, ph, pad, 0
    origin: vec4<i32>,  // kx, ky, cw, ch
    p0: vec4<f32>,      // strength, edge, cos, sin
    p1: vec4<f32>,      // corner, blur, paper_r, paper_g
    p2: vec4<f32>,      // paper_b, 0, 0, 0
};
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> taps: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> c: C;

fn luma(v: vec3<f32>) -> f32 { return 0.299 * v.r + 0.587 * v.g + 0.114 * v.b; }

fn sample(ax: i32, ay: i32) -> vec3<f32> {
    let cw = max(c.origin.z, 1);
    let ch = max(c.origin.w, 1);
    let x = clamp(ax, 0, cw - 1);
    let y = clamp(ay, 0, ch - 1);
    let px = x + i32(c.meta.z) - c.origin.x;
    let py = y + i32(c.meta.z) - c.origin.y;
    if (px < 0 || py < 0 || px >= i32(c.meta.x) || py >= i32(c.meta.y)) {
        return vec3<f32>(c.p1.z, c.p1.w, c.p2.x);
    }
    let p = src[py * i32(c.meta.x) + px];
    if (p.a <= 1e-6) { return vec3<f32>(c.p1.z, c.p1.w, c.p2.x); }
    return p.rgb / p.a;
}

fn tap_r(cx: i32, cy: i32, bdx: i32, bdy: i32) -> f32 {
    return sample(cx, cy).r * 0.4
        + sample(cx + bdx, cy + bdy).r * 0.22
        + sample(cx - bdx, cy - bdy).r * 0.22
        + sample(cx + bdx * 2, cy + bdy * 2).r * 0.08
        + sample(cx - bdx * 2, cy - bdy * 2).r * 0.08;
}
fn tap_b(cx: i32, cy: i32, bdx: i32, bdy: i32) -> f32 {
    return sample(cx, cy).b * 0.4
        + sample(cx + bdx, cy + bdy).b * 0.22
        + sample(cx - bdx, cy - bdy).b * 0.22
        + sample(cx + bdx * 2, cy + bdy * 2).b * 0.08
        + sample(cx - bdx * 2, cy - bdy * 2).b * 0.08;
}
fn tap_g(cx: i32, cy: i32, bdx: i32, bdy: i32) -> f32 {
    return sample(cx, cy).g * 0.4
        + sample(cx + bdx, cy + bdy).g * 0.22
        + sample(cx - bdx, cy - bdy).g * 0.22
        + sample(cx + bdx * 2, cy + bdy * 2).g * 0.08
        + sample(cx - bdx * 2, cy - bdy * 2).g * 0.08;
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = i32(id.x);
    let y = i32(id.y);
    let w = i32(c.meta.x) - 2 * i32(c.meta.z);
    let h = i32(c.meta.y) - 2 * i32(c.meta.z);
    if (x >= w || y >= h) { return; }
    let ax = c.origin.x + x;
    let ay = c.origin.y + y;
    let alpha = src[(y + i32(c.meta.z)) * i32(c.meta.x) + (x + i32(c.meta.z))].a;
    let oi = y * w + x;
    if (alpha <= 0.0) {
        out[oi] = vec4<f32>(0.0, 0.0, 0.0, 0.0);
        return;
    }
    let strength = c.p0.x;
    let edge_sharpen = c.p0.y;
    let cos = c.p0.z;
    let sin = c.p0.w;
    let corner_boost = c.p1.x;
    let dynamic_blur = c.p1.y;
    let base_offset = max(strength / 100.0 * 12.0, 0.25);

    let base = sample(ax, ay);
    let center_luma = luma(base);
    var edge_mask = 0.0;
    if (edge_sharpen > 1e-6) {
        let l = sample(ax - 1, ay);
        let r = sample(ax + 1, ay);
        let up = sample(ax, ay - 1);
        let d = sample(ax, ay + 1);
        let gx = abs(luma(r) - luma(l));
        let gy = abs(luma(d) - luma(up));
        edge_mask = clamp((gx + gy) * 1.75, 0.0, 1.0);
    }
    let cw = max(c.origin.z, 1);
    let ch = max(c.origin.w, 1);
    let edge_distance = min(min(ax, ay), min(max(cw - 1 - ax, 0), max(ch - 1 - ay, 0)));
    let edge_t = 1.0 - clamp(f32(edge_distance) / (f32(min(cw, ch)) * 0.5), 0.0, 1.0);
    let edge_norm = edge_t * edge_t * (3.0 - 2.0 * edge_t);
    let highlight0 = clamp((center_luma - 0.55) / 0.45, 0.0, 1.0);
    let highlight = highlight0 * highlight0 * (3.0 - 2.0 * highlight0);
    let offset_scale = 1.0 + edge_mask * edge_sharpen * 1.5 + edge_norm * corner_boost * 5.25;
    let dx = round(cos * base_offset * offset_scale);
    let dy = round(sin * base_offset * offset_scale);
    let rx = ax + i32(dx);
    let ry = ay + i32(dy);
    let bx = ax - i32(dx);
    let by = ay - i32(dy);
    let blur_radius = base_offset * dynamic_blur * (0.35 + highlight * 1.85);
    var rgb = vec3<f32>(0.0, 0.0, 0.0);
    if (blur_radius <= 0.45) {
        rgb = vec3<f32>(sample(rx, ry).r, base.g, sample(bx, by).b);
    } else {
        let bdx = round(cos * blur_radius);
        let bdy = round(sin * blur_radius);
        let r = tap_r(rx, ry, i32(bdx), i32(bdy));
        let b = tap_b(bx, by, i32(bdx), i32(bdy));
        let g_blur = tap_g(ax, ay, i32(bdx), i32(bdy));
        let mixv = clamp(dynamic_blur * (0.15 + highlight * 0.4), 0.0, 1.0);
        let g = base.g + (g_blur - base.g) * mixv;
        rgb = vec3<f32>(r, g, b);
    }
    out[oi] = vec4<f32>(rgb.r * alpha, rgb.g * alpha, rgb.b * alpha, alpha);
}
"#;

const SHADER: &str = r#"
struct P {
    pw: i32, ph: i32, ox: i32, oy: i32,
    w: i32, h: i32, count: u32, pad: u32,
    weight: f32, pad2: f32, pad3: f32, pad4: f32,
};
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> taps: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> p: P;

fn luma(c: vec3<f32>) -> f32 { return 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b; }

fn tap(center_luma: f32, center: vec3<f32>, nl: f32, nc: vec3<f32>, w: f32) -> f32 {
    let luma_term = abs(nl - center_luma) * 2.4;
    if (luma_term >= 1.0) { return w; }
    let d = nc - center;
    let chroma_sq = dot(d, d);
    if (chroma_sq * 2.1025 <= luma_term * luma_term * 0.9999) { return luma_term * w; }
    return min(max(sqrt(chroma_sq) * 1.45, luma_term), 1.0) * w;
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = i32(id.x);
    let y = i32(id.y);
    if (x >= p.w || y >= p.h) { return; }
    let px = p.ox + x;
    let py = p.oy + y;
    let i = py * p.pw + px;
    var v = 0.0;
    if (src[i].a > 0.0) {
        let c = src[i].rgb;
        let cl = luma(c);
        var acc = 0.0;
        for (var k = 0u; k < p.count; k = k + 1u) {
            let t = taps[k];
            let nx = px + i32(t.x);
            let ny = py + i32(t.y);
            if (nx < 0 || ny < 0 || nx >= p.pw || ny >= p.ph) { continue; }
            let ni = ny * p.pw + nx;
            acc = acc + tap(cl, c, luma(src[ni].rgb), src[ni].rgb, t.z);
        }
        v = clamp(acc / p.weight, 0.0, 1.0);
    }
    out[y * p.w + x] = v;
}
"#;

/// Готовые смещения кольца по толщине: строятся на процессоре один раз.
struct Taps {
    bytes: Vec<u8>,
    count: u32,
    weight: f32,
}

/// Буферы, которые живут между вызовами: создавать их на плитку дороже самого счёта.
struct Bufs {
    src: wgpu::Buffer,
    src_cap: u64,
    taps: wgpu::Buffer,
    taps_cap: u64,
    out: wgpu::Buffer,
    read: wgpu::Buffer,
    out_cap: u64,
    uniform: wgpu::Buffer,
}

pub struct Gpu {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    pipeline: wgpu::ComputePipeline,
    chroma_pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    taps: Mutex<Vec<(u32, Arc<Taps>)>>,
    bufs: Mutex<Option<Bufs>>,
    /// Один вызов шейдера за раз: буферы общие на устройство, а параллельные отправки
    /// только мешают друг другу.
    busy: Mutex<()>,
    failed: Mutex<bool>,
}

impl Gpu {
    pub fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>) -> Option<Self> {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("gpu_lineart"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let chroma_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_chroma"),
            source: wgpu::ShaderSource::Wgsl(CHROMA_SHADER.into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None };
        let storage = |read_only| wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_lineart"),
            entries: &[
                entry(0, storage(true)),
                entry(1, storage(true)),
                entry(2, storage(false)),
                entry(3, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("gpu_lineart"), bind_group_layouts: &[&layout], push_constant_ranges: &[] });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_lineart"),
            layout: Some(&pl),
            module: &module,
            entry_point: "main",
            compilation_options: Default::default(),
            cache: None,
        });
        let chroma_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_chroma"),
            layout: Some(&pl),
            module: &chroma_module,
            entry_point: "main",
            compilation_options: Default::default(),
            cache: None,
        });
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let e = pollster::block_on(device.pop_error_scope());
        if let Some(e) = e {
            eprintln!("поле контура на видеокарте: {e}");
            return None;
        }
        Some(Self { device, queue, pipeline, chroma_pipeline, layout, taps: Mutex::new(Vec::new()), bufs: Mutex::new(None), busy: Mutex::new(()), failed: Mutex::new(false) })
    }

    /// Буферы нужного размера: пересоздаются только когда выросла плитка.
    fn ensure(&self, src_bytes: u64, taps_bytes: u64, out_bytes: u64) -> std::sync::MutexGuard<'_, Option<Bufs>> {
        let mut slot = self.bufs.lock().unwrap_or_else(|e| e.into_inner());
        let fits = slot.as_ref().is_some_and(|b| b.src_cap >= src_bytes && b.taps_cap >= taps_bytes && b.out_cap >= out_bytes);
        if !fits {
            let make = |size, usage| {
                self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("gpu_lineart"), size, usage, mapped_at_creation: false })
            };
            let src_cap = src_bytes.max(1).next_multiple_of(256);
            let taps_cap = taps_bytes.max(16).next_multiple_of(256);
            let out_cap = out_bytes.max(4).next_multiple_of(256);
            *slot = Some(Bufs {
                src: make(src_cap, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST),
                src_cap,
                taps: make(taps_cap, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST),
                taps_cap,
                out: make(out_cap, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC),
                read: make(out_cap, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ),
                out_cap,
                uniform: make(65536, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST),
            });
        }
        slot
    }

    fn taps_for(&self, thickness: f32) -> Arc<Taps> {
        let key = thickness.to_bits();
        if let Ok(mut list) = self.taps.lock() {
            if let Some((_, t)) = list.iter().find(|(k, _)| *k == key) {
                return t.clone();
            }
            let (offsets, weight) = paint_core::adjust::line_art_taps(thickness);
            let mut bytes = Vec::with_capacity(offsets.len() * 16);
            for o in &offsets {
                for v in o {
                    bytes.extend_from_slice(&v.to_le_bytes());
                }
            }
            let t = Arc::new(Taps { bytes, count: offsets.len() as u32, weight });
            list.push((key, t.clone()));
            if list.len() > 16 {
                list.remove(0);
            }
            return t;
        }
        let (offsets, weight) = paint_core::adjust::line_art_taps(thickness);
        let mut bytes = Vec::with_capacity(offsets.len() * 16);
        for o in &offsets {
            for v in o {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        Arc::new(Taps { bytes, count: offsets.len() as u32, weight })
    }

    fn field_inner(&self, padded: &[[f32; 4]], pw: usize, ph: usize, ox: usize, oy: usize, w: usize, h: usize, thickness: f32) -> Option<Vec<f32>> {
        let timing = std::env::var_os("PAINT_GL_TIMING").is_some();
        let t0 = std::time::Instant::now();
        if w == 0 || h == 0 || ox + w > pw || oy + h > ph {
            return None;
        }
        let taps = self.taps_for(thickness);
        if taps.count == 0 {
            return None;
        }
        // источник — предумноженные f32, как в процессорном буфере
        let mut src = Vec::with_capacity(pw * ph * 16);
        for p in padded {
            for v in p {
                src.extend_from_slice(&v.to_le_bytes());
            }
        }
        let bytes = (w * h * 4) as u64;
        let params: [u32; 12] = [pw as u32, ph as u32, ox as u32, oy as u32, w as u32, h as u32, taps.count, 0, taps.weight.to_bits(), 0, 0, 0];
        let uniform_bytes: Vec<u8> = params.iter().flat_map(|v| v.to_le_bytes()).collect();
        let guard = self.ensure(src.len() as u64, taps.bytes.len() as u64, bytes);
        let Some(b) = guard.as_ref() else { return None };
        self.queue.write_buffer(&b.src, 0, &src);
        self.queue.write_buffer(&b.taps, 0, &taps.bytes);
        self.queue.write_buffer(&b.uniform, 0, &uniform_bytes);
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_lineart"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: b.src.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: b.taps.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: b.out.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: b.uniform.as_entire_binding() },
            ],
        });
        // проверку шейдера и нехватку памяти достаточно сделать один раз: каждый
        // `pop_error_scope` — ещё один синхронный опрос устройства, а поле зовут каждый кадр
        static CHECKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let check = !CHECKED.swap(true, std::sync::atomic::Ordering::Relaxed);
        if check {
            self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        }
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((w as u32).div_ceil(16), (h as u32).div_ceil(16), 1);
        }
        enc.copy_buffer_to_buffer(&b.out, 0, &b.read, 0, bytes);
        let sub = self.queue.submit(Some(enc.finish()));
        let t_submit = t0.elapsed();
        let slice = b.read.slice(..bytes);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
        let mapped = rx.recv().unwrap_or(false);
        let t_map = t0.elapsed();
        if check {
            let (e1, e2) = (pollster::block_on(self.device.pop_error_scope()), pollster::block_on(self.device.pop_error_scope()));
            if let Some(e) = e1.or(e2) {
                eprintln!("поле контура на видеокарте: {e}");
                return None;
            }
        }
        if !mapped {
            return None;
        }
        let data = slice.get_mapped_range();
        let mut out = vec![0.0f32; w * h];
        for (o, px) in out.iter_mut().zip(data.as_chunks::<4>().0) {
            *o = f32::from_le_bytes(*px);
        }
        drop(data);
        b.read.unmap();
        if timing {
            eprintln!("поле контура: буферы+загрузка {t_submit:?}, счёт+ожидание {:?}, чтение {:?}", t_map - t_submit, t0.elapsed() - t_map);
        }
        Some(out)
    }

    /// Пачка полей за один заход на устройство: один submit, один poll, один map.
    fn field_many_inner(&self, qs: &[paint_core::document::FieldQuery<'_>]) -> Vec<Option<Vec<f32>>> {
        let mut out: Vec<Option<Vec<f32>>> = (0..qs.len()).map(|_| None).collect();
        for (base, chunk) in qs.chunks(256).enumerate() {
            let mut valid: Vec<usize> = Vec::new();
            let mut metas: Vec<(u64, u64, u64, u64, u64, u64, u64, u64, u32, u32)> = Vec::new();
            let mut taps_list: Vec<Arc<Taps>> = Vec::new();
            let mut src_total = 0u64;
            let mut taps_total = 0u64;
            let mut out_total = 0u64;
            let align = |v: u64| v.max(1).next_multiple_of(256);
            for (j, q) in chunk.iter().enumerate() {
                if q.w == 0 || q.h == 0 || q.ox + q.w > q.pw || q.oy + q.h > q.ph || q.padded.len() != q.pw * q.ph {
                    continue;
                }
                let taps = self.taps_for(q.thickness);
                if taps.count == 0 {
                    continue;
                }
                let src_len = (q.padded.len() * 16) as u64;
                let taps_len = taps.bytes.len() as u64;
                let out_len = (q.w * q.h * 4) as u64;
                let src_stride = align(src_len);
                let taps_stride = align(taps_len);
                let out_stride = align(out_len);
                valid.push(base + j);
                metas.push((
                    src_total,
                    src_len,
                    src_stride,
                    taps_total,
                    taps_len,
                    taps_stride,
                    out_total,
                    out_len,
                    q.w as u32,
                    q.h as u32,
                ));
                taps_list.push(taps);
                src_total += src_stride;
                taps_total += taps_stride;
                out_total += out_stride;
            }
            if metas.is_empty() {
                continue;
            }
            let guard = self.ensure(src_total, taps_total, out_total);
            let Some(b) = guard.as_ref() else { continue };
            // Пишем исходники и тапы плотно, с выравниванием 256 на запрос.
            let mut src_buf = vec![0u8; src_total as usize];
            let mut taps_buf = vec![0u8; taps_total as usize];
            let mut uni_buf = vec![0u8; metas.len() * 256];
            let mut bind_infos: Vec<(u64, u64, u64, u64, u64, u64, u32, u32)> = Vec::with_capacity(metas.len());
            for (j, q) in chunk.iter().enumerate() {
                let Some(pos) = valid.iter().position(|&i| i == base + j) else { continue };
                let (so, sl, _ss, to, tl, _ts, oo, ol, _w, _h) = metas[pos];
                let _ = j;
                let mut dst = so as usize;
                for p in q.padded {
                    for v in p {
                        let bytes = v.to_le_bytes();
                        src_buf[dst..dst + 4].copy_from_slice(&bytes);
                        dst += 4;
                    }
                }
                let tb = &taps_list[pos].bytes;
                taps_buf[to as usize..to as usize + tl as usize].copy_from_slice(tb);
                let taps = &taps_list[pos];
                let params: [u32; 12] = [q.pw as u32, q.ph as u32, q.ox as u32, q.oy as u32, q.w as u32, q.h as u32, taps.count, 0, taps.weight.to_bits(), 0, 0, 0];
                let mut udst = pos * 256;
                for v in params {
                    uni_buf[udst..udst + 4].copy_from_slice(&v.to_le_bytes());
                    udst += 4;
                }
                bind_infos.push((so, sl, to, tl, oo, ol, 0, 0));
            }
            self.queue.write_buffer(&b.src, 0, &src_buf);
            self.queue.write_buffer(&b.taps, 0, &taps_buf);
            self.queue.write_buffer(&b.uniform, 0, &uni_buf);
            let mut binds = Vec::with_capacity(metas.len());
            for (k, &(so, sl, to, tl, oo, ol, _, _)) in bind_infos.iter().enumerate() {
                let bind_k = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("gpu_lineart_batch"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &b.src, offset: so, size: Some(sl) }) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &b.taps, offset: to, size: Some(tl) }) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &b.out, offset: oo, size: Some(ol) }) },
                        wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &b.uniform, offset: (k * 256) as u64, size: Some(80) }) },
                    ],
                });
                binds.push((bind_k, metas[k]));
            }
            let mut enc = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipeline);
                for (bind_k, meta) in &binds {
                    pass.set_bind_group(0, bind_k, &[]);
                    pass.dispatch_workgroups((meta.8 as u32).div_ceil(16), (meta.9 as u32).div_ceil(16), 1);
                }
            }
            // out уже разложен с шагом 256, read той же формы — копируем одной командой.
            enc.copy_buffer_to_buffer(&b.out, 0, &b.read, 0, out_total);
            let sub = self.queue.submit(Some(enc.finish()));
            let slice = b.read.slice(..out_total);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r.is_ok());
            });
            self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            let mapped = rx.recv().unwrap_or(false);
            if !mapped {
                continue;
            }
            let data = slice.get_mapped_range();
            for (pos, &qi) in valid.iter().enumerate() {
                let (_so, _sl, _ss, _to, _tl, _ts, oo, ol, w, h) = metas[pos];
                let bytes = &data[oo as usize..oo as usize + ol as usize];
                let mut res = vec![0.0f32; w as usize * h as usize];
                for (o, px) in res.iter_mut().zip(bytes.as_chunks::<4>().0) {
                    *o = f32::from_le_bytes(*px);
                }
                out[qi] = Some(res);
            }
            drop(data);
            b.read.unmap();
        }
        out
    }
}

impl Gpu {
    #[allow(clippy::too_many_arguments)]
    fn chromatic_inner(
        &self,
        padded: &[[f32; 4]],
        pw: usize,
        ph: usize,
        pad: usize,
        key: (i32, i32),
        canvas: (i32, i32),
        paper: [f32; 3],
        ca: &paint_core::adjust::ChromaticAberration,
    ) -> Option<Vec<[f32; 4]>> {
        let timing = std::env::var_os("PAINT_CA_TIMING").is_some();
        let t0 = std::time::Instant::now();
        if pw == 0 || ph == 0 || padded.len() != pw * ph {
            return None;
        }
        let mut src = Vec::with_capacity(padded.len() * 16);
        for p in padded {
            for v in p {
                src.extend_from_slice(&v.to_le_bytes());
            }
        }
        let tile = paint_core::tile::TILE as usize;
        let bytes = (tile * tile * 16) as u64;
        let (kx, ky) = (key.0 * paint_core::tile::TILE, key.1 * paint_core::tile::TILE);
        let bits = |v: f32| v.to_bits();
        let params: [u32; 20] = [
            pw as u32,
            ph as u32,
            pad as u32,
            0,
            kx as u32,
            ky as u32,
            canvas.0.max(1) as u32,
            canvas.1.max(1) as u32,
            bits(ca.strength.clamp(0.0, 100.0)),
            bits(ca.edge_sharpen.clamp(0.0, 100.0) / 100.0),
            bits((ca.angle * std::f32::consts::PI / 180.0).cos()),
            bits((ca.angle * std::f32::consts::PI / 180.0).sin()),
            bits(ca.corner_boost.clamp(0.0, 500.0) / 500.0),
            bits(ca.dynamic_blur.clamp(0.0, 100.0) / 100.0),
            bits(paper[0]),
            bits(paper[1]),
            bits(paper[2]),
            0,
            0,
            0,
        ];
        let uniform_bytes: Vec<u8> = params.iter().flat_map(|v| v.to_le_bytes()).collect();
        let guard = self.ensure(src.len() as u64, 16, bytes);
        let Some(b) = guard.as_ref() else { return None };
        self.queue.write_buffer(&b.src, 0, &src);
        self.queue.write_buffer(&b.uniform, 0, &uniform_bytes);
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_chroma"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: b.src.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: b.taps.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: b.out.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: b.uniform.as_entire_binding() },
            ],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.chroma_pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((tile as u32).div_ceil(16), (tile as u32).div_ceil(16), 1);
        }
        enc.copy_buffer_to_buffer(&b.out, 0, &b.read, 0, bytes);
        let sub = self.queue.submit(Some(enc.finish()));
        let t_submit = t0.elapsed();
        let slice = b.read.slice(..bytes);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
        let mapped = rx.recv().unwrap_or(false);
        let t_map = t0.elapsed();
        if timing {
            eprintln!("色差: буферы+загрузка {t_submit:?}, счёт+ожидание {:?}", t_map - t_submit);
        }
        if !mapped {
            return None;
        }
        let data = slice.get_mapped_range();
        let mut out = vec![[0.0f32; 4]; tile * tile];
        for (o, px) in out.iter_mut().zip(data.as_chunks::<16>().0) {
            for i in 0..4 {
                o[i] = f32::from_le_bytes([px[i * 4], px[i * 4 + 1], px[i * 4 + 2], px[i * 4 + 3]]);
            }
        }
        drop(data);
        b.read.unmap();
        if timing {
            eprintln!("色差: чтение {:?}", t0.elapsed() - t_map);
        }
        Some(out)
    }
}

impl LineArtFieldGpu for Gpu {
    fn chromatic(
        &self,
        padded: &[[f32; 4]],
        pw: usize,
        ph: usize,
        pad: usize,
        key: (i32, i32),
        canvas: (i32, i32),
        paper: [f32; 3],
        ca: &paint_core::adjust::ChromaticAberration,
    ) -> Option<Vec<[f32; 4]>> {
        if *self.failed.lock().unwrap_or_else(|e| e.into_inner()) {
            return None;
        }
        let _one = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        let r = self.chromatic_inner(padded, pw, ph, pad, key, canvas, paper, ca);
        if r.is_none() {
            if let Ok(mut f) = self.failed.lock() {
                *f = true;
            }
        }
        r
    }

    
    fn field(&self, padded: &[[f32; 4]], pw: usize, ph: usize, ox: usize, oy: usize, w: usize, h: usize, thickness: f32) -> Option<Vec<f32>> {
        if *self.failed.lock().unwrap_or_else(|e| e.into_inner()) {
            return None;
        }
        let _one = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        let r = self.field_inner(padded, pw, ph, ox, oy, w, h, thickness);
        if r.is_none() {
            if let Ok(mut f) = self.failed.lock() {
                *f = true;
            }
        }
        r
    }
}

/// Устройство окна, когда оно готово.
static CURRENT: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);

pub fn set_current(device: &Arc<wgpu::Device>, queue: &Arc<wgpu::Queue>) {
    let mut slot = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        if std::env::var("PAINT_GPU_LINEART").as_deref() == Ok("off") {
            return;
        }
        *slot = Gpu::new(device.clone(), queue.clone()).map(Arc::new);
        if let Some(g) = slot.as_ref() {
            paint_core::document::set_line_art_field_gpu(Some(g.clone()));
        }
    }
}

pub fn current() -> Option<Arc<Gpu>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Option<Gpu> {
        let backends = wgpu::util::backend_bits_from_env().unwrap_or(wgpu::Backends::PRIMARY);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends, ..Default::default() });
        let mut adapters = instance.enumerate_adapters(backends);
        adapters.sort_by_key(|a| match a.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => 0,
            wgpu::DeviceType::IntegratedGpu => 1,
            wgpu::DeviceType::VirtualGpu => 2,
            wgpu::DeviceType::Cpu => 3,
            _ => 4,
        });
        let adapter = adapters.into_iter().next()?;
        eprintln!("устройство: {} ({:?})", adapter.get_info().name, adapter.get_info().backend);
        let (d, q) = pollster::block_on(adapter.request_device(&Default::default(), None)).ok()?;
        Gpu::new(Arc::new(d), Arc::new(q))
    }

    fn padded(n: usize) -> Vec<[f32; 4]> {
        let mut px = vec![[0.0f32; 4]; n * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                let a = if (x / 9 + y / 11) % 5 == 0 { 0.0 } else { 1.0 };
                px[y * n + x] = [v * a, (1.0 - v) * a, v * 0.5 * a, a];
            }
        }
        px
    }

    /// Видеокарта считает то же поле, что процессор (без устройства — пропуск).
    #[test]
    fn field_matches_cpu() {
        let Some(g) = device() else { return };
        let n = 84usize;
        let px = padded(n);
        for thickness in [3.0f32, 13.0, 24.0] {
            let gpu = g.field(&px, n, n, 10, 10, 64, 64, thickness).expect("считается");
            let cpu = paint_core::adjust::line_art_field(&px, n, n, 10, 10, 64, 64, thickness);
            let worst = gpu.iter().zip(&cpu).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            eprintln!("толщина {thickness}: худшая разница {worst}");
            assert!(worst < 0.002, "толщина {thickness}: разница {worst}");
        }
    }

    /// Видеокарта считает ту же хроматическую аберрацию, что процессор (без устройства — пропуск).
    #[test]
    fn chromatic_matches_cpu() {
        use paint_core::adjust::ChromaticAberration;
        let Some(g) = device() else { return };
        let n = 84usize;
        let px = padded(n);
        let ca = ChromaticAberration { strength: 98.0, edge_sharpen: 34.0, angle: 0.0, corner_boost: 32.0, dynamic_blur: 62.0, ..Default::default() };
        let gpu = g.chromatic(&px, n, n, 10, (0, 0), (64, 64), [1.0, 1.0, 1.0], &ca).expect("считается");
        let mut cpu = vec![[0.0f32; 4]; 64 * 64];
        for y in 0..64 {
            for x in 0..64 {
                cpu[y * 64 + x][3] = px[(y + 10) * n + x + 10][3];
            }
        }
        paint_core::adjust_fx::chromatic_apply(&mut cpu, &px, n, 10, (0, 0), (64, 64), [1.0, 1.0, 1.0], &ca);
        let worst = gpu.iter().zip(&cpu).flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| (x - y).abs())).fold(0.0f32, f32::max);
        eprintln!("色差: худшая разница {worst}");
        assert!(worst < 0.02, "色差: разница {worst}");
    }

    /// Замер: `cargo test --release -p paint-app gpu_lineart_speed -- --ignored --nocapture`.
    #[test]
    #[ignore = "замер"]
    fn gpu_lineart_speed() {
        let Some(g) = device() else { return };
        let n = 84usize;
        let px = padded(n);
        for pass in 0..12 {
            let t = std::time::Instant::now();
            std::hint::black_box(g.field(&px, n, n, 10, 10, 64, 64, 13.0).expect("считается"));
            eprintln!("видеокарта, проход {pass}: {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        std::hint::black_box(paint_core::adjust::line_art_field(&px, n, n, 10, 10, 64, 64, 13.0));
        eprintln!("процессор: {:?}", t.elapsed());
    }

    fn painted(w: u32, h: u32, layers: usize) -> paint_core::Document {
        use paint_core::pixel::from_rgba8;
        use paint_core::tile::{ColorMap, TILE};
        let mut doc = paint_core::Document::new(w, h);
        doc.layers.clear();
        let (tw, th) = ((w as i32 + TILE - 1) / TILE, (h as i32 + TILE - 1) / TILE);
        for l in 0..layers {
            let mut layer = paint_core::Layer::new(&format!("l{l}"));
            let mut px = ColorMap::new();
            for ty in 0..th {
                for tx in 0..tw {
                    let t = px.tile_mut((tx, ty));
                    for i in 0..t.0.len() {
                        let (x, y) = ((i % 64) as i32 + tx * TILE, (i / 64) as i32 + ty * TILE);
                        if (x / 8 + y / 8 + l as i32 * 3) % 7 != 0 {
                            t.0[i] = from_rgba8([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, ((x * 3 + y + l as i32 * 31) % 256) as u8]);
                        }
                    }
                }
            }
            layer.pixels = px;
            doc.layers.push(layer);
        }
        doc
    }

    /// Шаг штриха с тремя коррекциями: поле на видеокарте, соседи из кэша. Замер.
    #[test]
    #[ignore = "замер"]
    fn stroke_with_gpu_line_art_speed() {
        use paint_core::adjust::{Adjust, CmykScreen, Halftone, LineArt};
        let Some(g) = device() else { return };
        if std::env::var_os("PAINT_GPU_LINEART").is_some_and(|v| v == "off") {
            paint_core::document::set_line_art_field_gpu(None);
        } else {
            paint_core::document::set_line_art_field_gpu(Some(Arc::new(g)));
        }
        let adj = |a: Adjust| {
            let mut l = paint_core::Layer::new("adj");
            l.adjust = Some(a);
            l
        };
        for (label, extra) in [("LineArt", 1usize), ("все три", 3)] {
            let mut doc = painted(2048, 2048, 4);
            if extra == 1 {
                doc.layers.push(adj(Adjust::LineArt(LineArt::default())));
            } else {
                doc.layers.push(adj(Adjust::CmykScreenPrint(CmykScreen::default())));
                doc.layers.push(adj(Adjust::Halftone(Halftone::default())));
                doc.layers.push(adj(Adjust::LineArt(LineArt::default())));
            }
            for y in 4..11 {
                for x in 3..15 {
                    std::hint::black_box(doc.render_tile((x, y)));
                }
            }
            let mut params = paint_core::BrushParams::default();
            params.size = 60.0;
            let mut live = paint_core::LiveStroke::new(vec![0], paint_core::Stroke::new(params), [30, 60, 200]);
            let mut worst = 0.0f64;
            let mut steps: Vec<f64> = Vec::new();
            for i in 0..40 {
                let p = paint_core::InputPoint { x: 400.0 + i as f32 * 6.0, y: 500.0, pressure: 1.0 };
                live.stroke.add_point(p);
                let t = std::time::Instant::now();
                let keys = doc.live_update(&mut live);
                let mut batch: Vec<(i32, i32)> = Vec::new();
                for k in keys {
                    batch.push(k);
                    // как окно: сосед только если краска подошла к его стороне ближе 10 px
                    let Some(m) = live.stroke.mask.tiles.get(&k) else { continue };
                    let (mut l, mut r, mut t, mut b) = (false, false, false, false);
                    for py in 0..64usize {
                        for px in 0..64usize {
                            if m.0[py * 64 + px] == 0 {
                                continue;
                            }
                            l |= px < 10;
                            r |= px >= 54;
                            t |= py < 10;
                            b |= py >= 54;
                        }
                    }
                    for (on, dx, dy) in [(l, -1, 0), (r, 1, 0), (t, 0, -1), (b, 0, 1), (l && t, -1, -1), (r && t, 1, -1), (l && b, -1, 1), (r && b, 1, 1)] {
                        if on {
                            batch.push((k.0 + dx, k.1 + dy));
                        }
                    }
                }
                // как в окне: пачку считают потоки
                let next = std::sync::atomic::AtomicUsize::new(0);
                let threads = paint_core::threads();
                std::thread::scope(|s| {
                    for _ in 0..threads.min(batch.len().max(1)) {
                        let next = &next;
                        let batch = &batch;
                        let doc = &doc;
                        s.spawn(move || loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(k) = batch.get(i) else { break };
                            std::hint::black_box(doc.render_tile(*k));
                        });
                    }
                });
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                worst = worst.max(ms);
                steps.push(ms);
            }
            steps.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let p50 = steps[steps.len() / 2];
            let p90 = steps[steps.len() * 9 / 10];
            eprintln!("{label}: шаг штриха худший {worst:.2} мс, медиана {p50:.2}, 90% {p90:.2}");
        }
        paint_core::document::set_line_art_field_gpu(None);
    }

    /// Сколько стоит плитка показа с коррекциями, когда поле считает видеокарта.
    #[test]
    #[ignore = "замер"]
    fn render_tile_with_gpu_speed() {
        use paint_core::adjust::{Adjust, CmykScreen, Halftone, LineArt};
        let Some(g) = device() else { return };
        paint_core::document::set_line_art_field_gpu(Some(Arc::new(g)));
        let adj = |a: Adjust| {
            let mut l = paint_core::Layer::new("adj");
            l.adjust = Some(a);
            l
        };
        for (label, extra) in [("LineArt", 1usize), ("CMYK+Halftone+LineArt", 4)] {
            let mut doc = painted(2048, 2048, 4);
            if extra == 1 {
                doc.layers.push(adj(Adjust::LineArt(LineArt::default())));
            } else {
                doc.layers.push(adj(Adjust::CmykScreenPrint(CmykScreen::default())));
                doc.layers.push(adj(Adjust::Halftone(Halftone::default())));
                doc.layers.push(adj(Adjust::LineArt(LineArt::default())));
            }
            let dr = doc.display_render();
            let t = std::time::Instant::now();
            std::hint::black_box(doc.render_tile_with((3, 2), &dr));
            let first = t.elapsed();
            let mut worst = 0.0f64;
            for k in [(4, 2), (5, 3), (6, 4), (7, 5)] {
                let t = std::time::Instant::now();
                std::hint::black_box(doc.render_tile_with(k, &dr));
                worst = worst.max(t.elapsed().as_secs_f64() * 1000.0);
            }
            eprintln!("{label}: первая плитка {first:?}, дальше худшая {worst:.2} мс");
        }
    }
}

