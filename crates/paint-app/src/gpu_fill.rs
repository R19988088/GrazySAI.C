//! Замыкание барьера для «Обводка и заливка» на видеокарте.
//!
//! Семантика 1:1 совпадает с `paint_core::enclose_fill::close_barrier_cpu`:
//! box closing радиуса ceil(gap/2) и (при gap>=3) точное 45° диагональное замыкание.
//! Пиксели нигде не покидают видеопамять до самого конца: все проходы идут в одном
//! command encoder, наружу отдаётся только готовый закрытый барьер (1 байт/пиксель).

use eframe::wgpu;
use std::sync::{Arc, Mutex, OnceLock};

const SHADER: &str = r#"
struct U {
    dims: vec4<u32>,
};
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read> a: array<u32>;
@group(0) @binding(2) var<storage, read> b: array<u32>;
@group(0) @binding(3) var<storage, read_write> out: array<u32>;
@group(0) @binding(4) var<storage, read> packed: array<u32>;
@group(0) @binding(5) var<storage, read_write> pout: array<atomic<u32>>;

const STRIDE: u32 = 73u;
var<workgroup> sh: array<u32, 4088>;

fn src_at(i: u32) -> u32 {
    return (packed[i >> 2u] >> ((i & 3u) * 8u)) & 1u;
}
fn read_packed(x: i32, y: i32, w: i32, h: i32, neutral: u32) -> u32 {
    if (x < 0 || y < 0 || x >= w || y >= h) { return neutral; }
    return src_at(u32(y) * u32(w) + u32(x));
}
fn read_a(x: i32, y: i32, w: i32, h: i32, neutral: u32) -> u32 {
    if (x < 0 || y < 0 || x >= w || y >= h) { return neutral; }
    return a[u32(y) * u32(w) + u32(x)];
}
fn read_b(x: i32, y: i32, w: i32, h: i32, neutral: u32) -> u32 {
    if (x < 0 || y < 0 || x >= w || y >= h) { return neutral; }
    return b[u32(y) * u32(w) + u32(x)];
}

@compute @workgroup_size(16, 16, 1)
fn dilate_h(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    let r = i32(u.dims.z);
    let sx = 16 + 2 * r;
    let sy = 16 + 2 * r;
    let gx0 = i32(id.x) - i32(lid.x);
    let gy0 = i32(id.y) - i32(lid.y);
    let tid = lid.y * 16u + lid.x;
    var k = tid;
    while (k < u32(sx * sy)) {
        let lx = k % u32(sx);
        let ly = k / u32(sx);
        sh[ly * STRIDE + lx] = read_packed(gx0 - r + i32(lx), gy0 - r + i32(ly), w, h, 0u);
        k = k + 256u;
    }
    workgroupBarrier();
    if (tid < u32(sy)) {
        let rowb = tid * STRIDE;
        var acc = 0u;
        for (var lx: u32 = 0u; lx < u32(sx); lx = lx + 1u) {
            acc = acc + sh[rowb + lx];
            sh[rowb + lx] = acc;
        }
    }
    workgroupBarrier();
    if (i32(id.x) >= w || i32(id.y) >= h) { return; }
    let start = u32(lid.x);
    let end = u32(lid.x) + u32(2 * r);
    let rowb = u32(r + i32(lid.y)) * STRIDE;
    var before = 0u;
    if (start > 0u) { before = sh[rowb + start - 1u]; }
    let sum = sh[rowb + end] - before;
    out[u32(id.y) * u.dims.x + id.x] = select(0u, 1u, sum > 0u);
}

@compute @workgroup_size(16, 16, 1)
fn dilate_v(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    let r = i32(u.dims.z);
    let sx = 16 + 2 * r;
    let sy = 16 + 2 * r;
    let gx0 = i32(id.x) - i32(lid.x);
    let gy0 = i32(id.y) - i32(lid.y);
    let tid = lid.y * 16u + lid.x;
    var k = tid;
    while (k < u32(sx * sy)) {
        let lx = k % u32(sx);
        let ly = k / u32(sx);
        sh[ly * STRIDE + lx] = read_a(gx0 - r + i32(lx), gy0 - r + i32(ly), w, h, 0u);
        k = k + 256u;
    }
    workgroupBarrier();
    if (tid < u32(sx)) {
        var acc = 0u;
        for (var ly: u32 = 0u; ly < u32(sy); ly = ly + 1u) {
            acc = acc + sh[ly * STRIDE + tid];
            sh[ly * STRIDE + tid] = acc;
        }
    }
    workgroupBarrier();
    if (i32(id.x) >= w || i32(id.y) >= h) { return; }
    let col = u32(r + i32(lid.x));
    let start = u32(lid.y);
    let end = u32(lid.y) + u32(2 * r);
    var before = 0u;
    if (start > 0u) { before = sh[(start - 1u) * STRIDE + col]; }
    let sum = sh[end * STRIDE + col] - before;
    out[u32(id.y) * u.dims.x + id.x] = select(0u, 1u, sum > 0u);
}

@compute @workgroup_size(16, 16, 1)
fn erode_h(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    let r = i32(u.dims.z);
    let sx = 16 + 2 * r;
    let sy = 16 + 2 * r;
    let gx0 = i32(id.x) - i32(lid.x);
    let gy0 = i32(id.y) - i32(lid.y);
    let tid = lid.y * 16u + lid.x;
    var k = tid;
    while (k < u32(sx * sy)) {
        let lx = k % u32(sx);
        let ly = k / u32(sx);
        sh[ly * STRIDE + lx] = read_a(gx0 - r + i32(lx), gy0 - r + i32(ly), w, h, 1u);
        k = k + 256u;
    }
    workgroupBarrier();
    if (tid < u32(sy)) {
        let rowb = tid * STRIDE;
        var acc = 0u;
        for (var lx: u32 = 0u; lx < u32(sx); lx = lx + 1u) {
            acc = acc + sh[rowb + lx];
            sh[rowb + lx] = acc;
        }
    }
    workgroupBarrier();
    if (i32(id.x) >= w || i32(id.y) >= h) { return; }
    let start = u32(lid.x);
    let end = u32(lid.x) + u32(2 * r);
    let rowb = u32(r + i32(lid.y)) * STRIDE;
    var before = 0u;
    if (start > 0u) { before = sh[rowb + start - 1u]; }
    let sum = sh[rowb + end] - before;
    out[u32(id.y) * u.dims.x + id.x] = select(0u, 1u, sum == u32(2 * r + 1));
}

@compute @workgroup_size(16, 16, 1)
fn erode_v(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    let r = i32(u.dims.z);
    let sx = 16 + 2 * r;
    let sy = 16 + 2 * r;
    let gx0 = i32(id.x) - i32(lid.x);
    let gy0 = i32(id.y) - i32(lid.y);
    let tid = lid.y * 16u + lid.x;
    var k = tid;
    while (k < u32(sx * sy)) {
        let lx = k % u32(sx);
        let ly = k / u32(sx);
        sh[ly * STRIDE + lx] = read_a(gx0 - r + i32(lx), gy0 - r + i32(ly), w, h, 1u);
        k = k + 256u;
    }
    workgroupBarrier();
    if (tid < u32(sx)) {
        var acc = 0u;
        for (var ly: u32 = 0u; ly < u32(sy); ly = ly + 1u) {
            acc = acc + sh[ly * STRIDE + tid];
            sh[ly * STRIDE + tid] = acc;
        }
    }
    workgroupBarrier();
    if (i32(id.x) >= w || i32(id.y) >= h) { return; }
    let col = u32(r + i32(lid.x));
    let start = u32(lid.y);
    let end = u32(lid.y) + u32(2 * r);
    var before = 0u;
    if (start > 0u) { before = sh[(start - 1u) * STRIDE + col]; }
    let sum = sh[end * STRIDE + col] - before;
    out[u32(id.y) * u.dims.x + id.x] = select(0u, 1u, sum == u32(2 * r + 1));
}

@compute @workgroup_size(16, 16, 1)
fn diag_dilate(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    let r = i32(u.dims.w);
    let sx = 16 + 2 * r;
    let sy = 16 + 2 * r;
    let gx0 = i32(id.x) - i32(lid.x);
    let gy0 = i32(id.y) - i32(lid.y);
    let tid = lid.y * 16u + lid.x;
    var k = tid;
    while (k < u32(sx * sy)) {
        let lx = k % u32(sx);
        let ly = k / u32(sx);
        sh[ly * STRIDE + lx] = read_packed(gx0 - r + i32(lx), gy0 - r + i32(ly), w, h, 0u);
        k = k + 256u;
    }
    workgroupBarrier();
    if (i32(id.x) >= w || i32(id.y) >= h) { return; }
    let cx = r + i32(lid.x);
    let cy = r + i32(lid.y);
    var v = sh[u32(cy) * STRIDE + u32(cx)];
    if (v == 0u) {
        for (var d: i32 = 1; d <= r; d = d + 1) {
            let p1 = sh[u32(cy - d) * STRIDE + u32(cx - d)];
            let p2 = sh[u32(cy + d) * STRIDE + u32(cx + d)];
            let p3 = sh[u32(cy - d) * STRIDE + u32(cx + d)];
            let p4 = sh[u32(cy + d) * STRIDE + u32(cx - d)];
            if ((p1 | p2 | p3 | p4) != 0u) { v = 1u; break; }
        }
    }
    out[u32(id.y) * u.dims.x + id.x] = v;
}

@compute @workgroup_size(16, 16, 1)
fn diag_close(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    let r = i32(u.dims.w);
    let sx = 16 + 2 * r;
    let sy = 16 + 2 * r;
    let gx0 = i32(id.x) - i32(lid.x);
    let gy0 = i32(id.y) - i32(lid.y);
    let tid = lid.y * 16u + lid.x;
    var k = tid;
    while (k < u32(sx * sy)) {
        let lx = k % u32(sx);
        let ly = k / u32(sx);
        sh[ly * STRIDE + lx] = read_a(gx0 - r + i32(lx), gy0 - r + i32(ly), w, h, 0u);
        k = k + 256u;
    }
    workgroupBarrier();
    if (i32(id.x) >= w || i32(id.y) >= h) { return; }
    let idx = u32(id.y) * u.dims.x + id.x;
    var val = 0u;
    if (b[idx] != 0u) {
        val = 1u;
    } else if (a[idx] != 0u) {
        let cx = r + i32(lid.x);
        let cy = r + i32(lid.y);
        val = 1u;
        for (var d: i32 = 1; d <= r; d = d + 1) {
            let main_pair = (sh[u32(cy - d) * STRIDE + u32(cx - d)] != 0u) && (sh[u32(cy + d) * STRIDE + u32(cx + d)] != 0u);
            let anti_pair = (sh[u32(cy + d) * STRIDE + u32(cx - d)] != 0u) && (sh[u32(cy - d) * STRIDE + u32(cx + d)] != 0u);
            if (!(main_pair || anti_pair)) { val = 0u; break; }
        }
    }
    if (val != 0u) {
        atomicOr(&pout[idx >> 5u], 1u << (idx & 31u));
    }
}
@compute @workgroup_size(64, 1, 1)
fn pack_bits(@builtin(global_invocation_id) id: vec3<u32>) {
    let total_px = u.dims.x * u.dims.y;
    let total_words = (total_px + 31u) / 32u;
    let word = id.x;
    if (word >= total_words) { return; }
    let base = word * 32u;
    var v = 0u;
    for (var k: u32 = 0u; k < 32u; k = k + 1u) {
        let idx = base + k;
        if (idx < total_px) {
            if (a[idx] != 0u) { v = v | (1u << k); }
        }
    }
    out[word] = v;
}
"#;

const fn make_bit_table() -> [[u8; 8]; 256] {
    let mut t = [[0u8; 8]; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut k = 0usize;
        while k < 8 {
            t[i][k] = ((i >> k) & 1) as u8;
            k += 1;
        }
        i += 1;
    }
    t
}
const BIT_TABLE: [[u8; 8]; 256] = make_bit_table();

struct Pipelines {
    layout: wgpu::BindGroupLayout,
    list: Vec<wgpu::ComputePipeline>,
}

#[derive(Default)]
struct Cache {
    cap: usize,
    dummy: Option<wgpu::Buffer>,
    dummy_w: Option<wgpu::Buffer>,
    uniform: Option<wgpu::Buffer>,
    src: Option<wgpu::Buffer>,
    a: Option<wgpu::Buffer>,
    b: Option<wgpu::Buffer>,
    c: Option<wgpu::Buffer>,
    pack_out: Option<wgpu::Buffer>,
    read: Option<wgpu::Buffer>,
}

/// Видеокарта окна.
#[derive(Clone)]
pub struct Gpu {
    pub device: Arc<wgpu::Device>,
    pub queue: Arc<wgpu::Queue>,
    pipelines: Arc<OnceLock<Pipelines>>,
    cache: Arc<Mutex<Cache>>,
}

static CURRENT: Mutex<Option<Gpu>> = Mutex::new(None);

pub fn set_current(device: &Arc<wgpu::Device>, queue: &Arc<wgpu::Queue>) {
    let mut g = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() && std::env::var("PAINT_GPU_FILL").as_deref() != Ok("off") {
        *g = Some(Gpu { device: device.clone(), queue: queue.clone(), pipelines: Arc::default(), cache: Arc::default() });
    }
}

pub fn current() -> Option<Gpu> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Заранее скомпилировать шейдеры, чтобы первый щелчок не ждал компиляции.
pub fn prewarm() {
    if let Some(g) = current() {
        let _ = g.pipelines();
    }
}

fn storage(read_only: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None }
}

impl Gpu {
    fn pipelines(&self) -> &Pipelines {
        self.pipelines.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_fill"),
                source: wgpu::ShaderSource::Wgsl(SHADER.into()),
            });
            let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty,
                count: None,
            };
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_fill"),
                entries: &[
                    entry(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                    entry(1, storage(true)),
                    entry(2, storage(true)),
                    entry(3, storage(false)),
                    entry(4, storage(true)),
                    entry(5, storage(false)),
                ],
            });
            let pipeline_layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("gpu_fill"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            let list = ["dilate_h", "dilate_v", "erode_h", "erode_v", "diag_dilate", "diag_close", "pack_bits"]
                .iter()
                .map(|entry_point| {
                    self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                        label: Some("gpu_fill"),
                        layout: Some(&pipeline_layout),
                        module: &module,
                        entry_point,
                        compilation_options: Default::default(),
                        cache: None,
                    })
                })
                .collect();
            Pipelines { layout, list }
        })
    }

    fn ensure_buf(
        device: &wgpu::Device,
        slot: &mut Option<wgpu::Buffer>,
        size: u64,
        usage: wgpu::BufferUsages,
        label: &str,
    ) {
        let need = size.max(4);
        let recreate = match slot {
            Some(b) => b.size() < need,
            None => true,
        };
        if recreate {
            *slot = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: need.max(16),
                usage,
                mapped_at_creation: false,
            }));
        }
    }

    /// Закрыть барьер (0/1) как `close_barrier_cpu`; вернуть упакованные биты (без распаковки).
    pub fn close_bits(&self, barrier: &[u8], w: usize, h: usize, gap: usize) -> Option<paint_core::enclose_fill::ClosedMask> {
        use paint_core::enclose_fill::ClosedMask;
        use wgpu::util::DeviceExt;
        if w == 0 || h == 0 || barrier.len() != w * h {
            return None;
        }
        if gap == 0 {
            return Some(ClosedMask::Bytes(barrier.to_vec()));
        }
        let n = w * h;
        let r_box = gap.div_ceil(2) as u32;
        let r_diag = ((gap * 7) / 20).max(1) as u32;
        let byte_len = n as u64 * 4;
        let packed_len = n.div_ceil(4) as u64 * 4;

        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let c = &mut *cache;
        if c.dummy.is_none() {
            c.dummy = Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("gpu_fill_dummy"),
                contents: &[0u8; 16],
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            }));
        }
        if c.dummy_w.is_none() {
            c.dummy_w = Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("gpu_fill_dummy_w"),
                contents: &[0u8; 16],
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            }));
        }
        if c.uniform.is_none() {
            c.uniform = Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("gpu_fill_uniform"),
                contents: &[0u8; 16],
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            }));
        }
        let storage_usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        Self::ensure_buf(&self.device, &mut c.src, packed_len, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_fill_src");
        Self::ensure_buf(&self.device, &mut c.a, byte_len, storage_usage, "gpu_fill_a");
        Self::ensure_buf(&self.device, &mut c.b, byte_len, storage_usage, "gpu_fill_b");
        let words = n.div_ceil(32);
        let word_bytes = words as u64 * 4;
        Self::ensure_buf(&self.device, &mut c.c, byte_len, storage_usage, "gpu_fill_c");
        Self::ensure_buf(&self.device, &mut c.pack_out, word_bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST, "gpu_fill_pack");
        Self::ensure_buf(&self.device, &mut c.read, word_bytes, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, "gpu_fill_read");
        c.cap = c.cap.max(n);

        let src = c.src.as_ref()?;
        // Буфер упакован по байту на пиксель; дописываем только хвостовое выравнивание до 4 байт.
        let whole = n & !3;
        if whole > 0 {
            self.queue.write_buffer(src, 0, &barrier[..whole]);
        }
        let rem = n & 3;
        if rem > 0 {
            let mut tail = [0u8; 4];
            tail[..rem].copy_from_slice(&barrier[whole..]);
            self.queue.write_buffer(src, whole as u64, &tail);
        }
        let params: [u32; 4] = [w as u32, h as u32, r_box, r_diag];
        let param_bytes: Vec<u8> = params.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.queue.write_buffer(c.uniform.as_ref()?, 0, &param_bytes);

        let dummy = c.dummy.as_ref()?;
        let dummy_w = c.dummy_w.as_ref()?;
        let uniform = c.uniform.as_ref()?;
        let a_buf = c.a.as_ref()?;
        let b_buf = c.b.as_ref()?;
        let c_buf = c.c.as_ref()?;
        let pack_buf = c.pack_out.as_ref()?;
        let read = c.read.as_ref()?;

        let pl = self.pipelines();
        let make_bg = |in1: &wgpu::Buffer, in2: &wgpu::Buffer, dst: &wgpu::Buffer, packed: &wgpu::Buffer, pout: &wgpu::Buffer| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_fill"),
                layout: &pl.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: in1.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: in2.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: dst.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: packed.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: pout.as_entire_binding() },
                ],
            })
        };
        let bg_dil_h = make_bg(dummy, dummy, a_buf, src, dummy_w);
        let bg_dil_v = make_bg(a_buf, dummy, b_buf, dummy, dummy_w);
        let bg_ero_h = make_bg(b_buf, dummy, a_buf, dummy, dummy_w);
        let bg_ero_v = make_bg(a_buf, dummy, b_buf, dummy, dummy_w);
        let bg_diag_dil = make_bg(dummy, dummy, a_buf, src, dummy_w);
        let bg_diag_close = make_bg(a_buf, b_buf, c_buf, dummy, pack_buf);

        let gx = (w as u32).div_ceil(16);
        let gy = (h as u32).div_ceil(16);
        let mut enc = self.device.create_command_encoder(&Default::default());
        if gap >= 3 {
            enc.clear_buffer(pack_buf, 0, None);
        }
        let mut run = |idx: usize, bind: &wgpu::BindGroup| {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pl.list[idx]);
            pass.set_bind_group(0, bind, &[]);
            pass.dispatch_workgroups(gx, gy, 1);
        };
        run(0, &bg_dil_h);
        run(1, &bg_dil_v);
        run(2, &bg_ero_h);
        run(3, &bg_ero_v);
        if gap >= 3 {
            run(4, &bg_diag_dil);
            run(5, &bg_diag_close);
        } else {
            let final_buf = b_buf;
            let bg_pack = make_bg(final_buf, dummy, pack_buf, dummy, dummy_w);
            let pack_words = words as u32;
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&pl.list[6]);
                pass.set_bind_group(0, &bg_pack, &[]);
                pass.dispatch_workgroups(pack_words.div_ceil(64), 1, 1);
            }
        }
        enc.copy_buffer_to_buffer(pack_buf, 0, read, 0, word_bytes);
        let sub = self.queue.submit(Some(enc.finish()));

        let slice = read.slice(..word_bytes);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
        let mapped = rx.recv().unwrap_or(false);
        if !mapped {
            return None;
        }
        let mut words_out = Vec::<u32>::with_capacity(words);
        unsafe { words_out.set_len(words); }
        {
            let data = slice.get_mapped_range();
            for (dst, src) in words_out.iter_mut().zip(data.chunks_exact(4)) {
                *dst = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            }
        }
        read.unmap();
        Some(ClosedMask::Bits { words: words_out, len: n })
    }

    /// Байтовая обёртка (проверка совпадения с CPU и стенды).
    pub fn close(&self, barrier: &[u8], w: usize, h: usize, gap: usize) -> Option<Vec<u8>> {
        use paint_core::enclose_fill::ClosedMask;
        let mask = self.close_bits(barrier, w, h, gap)?;
        match mask {
            ClosedMask::Bytes(b) => Some(b),
            ClosedMask::Bits { words, len } => {
                let mut out = Vec::<u8>::with_capacity(len);
                unsafe { out.set_len(len); }
                let mut chunks: Vec<(usize, &mut [u8])> = out.chunks_mut(65536).enumerate().collect();
                paint_core::par::for_each(&mut chunks, |(ci, chunk)| {
                    let start = *ci * 65536;
                    let end = (start + chunk.len()).min(words.len() * 32);
                    let mut i = start;
                    while i + 32 <= end {
                        let wv = words[i / 32];
                        let o = i - start;
                        chunk[o..o + 8].copy_from_slice(&BIT_TABLE[(wv & 0xff) as usize]);
                        chunk[o + 8..o + 16].copy_from_slice(&BIT_TABLE[((wv >> 8) & 0xff) as usize]);
                        chunk[o + 16..o + 24].copy_from_slice(&BIT_TABLE[((wv >> 16) & 0xff) as usize]);
                        chunk[o + 24..o + 32].copy_from_slice(&BIT_TABLE[((wv >> 24) & 0xff) as usize]);
                        i += 32;
                    }
                    while i < end {
                        chunk[i - start] = ((words[i / 32] >> (i % 32)) & 1) as u8;
                        i += 1;
                    }
                });
                Some(out)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paint_core::enclose_fill::{
        build_and_commit_with_data, build_coverage_cpu, build_coverage_with_data, close_barrier_cpu,
        commit_coverage, EncloseFillOptions, ReferMode,
    };
    use paint_core::Document;

    fn gpu() -> Option<Gpu> {
        if let Some(g) = current() {
            return Some(g);
        }
        let (d, q) = crate::gpu_device::device()?;
        set_current(&d, &q);
        current()
    }

    /// Оконное устройство eframe создаётся с базовыми лимитами WebGPU (не более 256
    /// вызовов на группу). Тест должен ловить падение пайплайна на таких лимитах.
    #[test]
    fn gpu_shader_fits_default_limits() {
        use eframe::wgpu;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::all(), ..Default::default() });
        let Some(adapter) = instance.enumerate_adapters(wgpu::Backends::all()).into_iter().next() else {
            println!("GPU недоступен — пропуск");
            return;
        };
        let desc = wgpu::DeviceDescriptor {
            label: Some("gpu_fill_default_limits"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(&desc, None)) else {
            println!("GPU недоступен — пропуск");
            return;
        };
        let g = Gpu { device: Arc::new(device), queue: Arc::new(queue), pipelines: Arc::default(), cache: Arc::default() };
        let (w, h) = (97usize, 73usize);
        let mut pat = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let dx = x as f64 + 0.5 - 48.0;
                let dy = y as f64 + 0.5 - 36.0;
                let rr = (dx * dx + dy * dy).sqrt();
                if (20.0..=24.0).contains(&rr) && dy.atan2(dx).to_degrees().abs() > 15.0 {
                    pat[y * w + x] = 1;
                }
            }
        }
        let got = g.close(&pat, w, h, 12).expect("GPU close");
        let want = close_barrier_cpu(&pat, w, h, 12);
        assert_eq!(got, want, "default-limits GPU close mismatch");
    }

    #[test]
    fn gpu_close_matches_cpu() {
        let Some(g) = gpu() else {
            println!("GPU недоступен — пропуск");
            return;
        };
        let mut seed = 0x1234_5678u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as u32
        };
        let (w, h) = (173usize, 131usize);
        let mut pats: Vec<Vec<u8>> = Vec::new();
        // случайные точки/линии
        let mut r = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let v = rnd() % 100;
                let line = (y % 17 == 0 && x % 3 != 0) || (x % 23 == 0 && y % 5 != 0);
                if v < 4 || (line && v < 45) {
                    r[y * w + x] = 1;
                }
            }
        }
        pats.push(r);
        // кольцо с щелью
        let mut ring = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let dx = x as f64 + 0.5 - 86.0;
                let dy = y as f64 + 0.5 - 65.0;
                let rr = (dx * dx + dy * dy).sqrt();
                if (38.0..=42.0).contains(&rr) && dy.atan2(dx).to_degrees().abs() > 14.0 {
                    ring[y * w + x] = 1;
                }
            }
        }
        pats.push(ring);
        for (pi, pat) in pats.iter().enumerate() {
            for gap in [0usize, 1, 2, 3, 5, 10, 20, 40] {
                let want = close_barrier_cpu(pat, w, h, gap);
                let got = g.close(pat, w, h, gap).expect("GPU close");
                let diff = got.iter().zip(&want).filter(|(a, b)| a != b).count();
                if diff != 0 {
                    for y in 0..h.min(12) {
                        let gs: String = (0..w).map(|x| if got[y * w + x] != 0 { '#' } else { '.' }).collect();
                        let ws: String = (0..w).map(|x| if want[y * w + x] != 0 { '#' } else { '.' }).collect();
                        let ss: String = (0..w).map(|x| if pat[y * w + x] != 0 { '#' } else { '.' }).collect();
                        println!("y={y:02} s {ss}\n     g {gs}\n     w {ws}");
                    }
                    for y in 0..h {
                        let c = (0..w).filter(|&x| got[y * w + x] != want[y * w + x]).count();
                        if c > 0 { print!("[{y}:{c}] "); }
                    }
                    println!();
                }
                assert_eq!(diff, 0, "pattern={pi} gap={gap} diff={diff}");
            }
        }
    }

    fn parity_doc() -> (Document, Vec<[f64; 2]>) {
        let (w, h) = (173u32, 131u32);
        let mut doc = Document::new(w, h);
        doc.background = None;
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let dx = x as f64 + 0.5 - 86.0;
                let dy = y as f64 + 0.5 - 65.0;
                let rr = (dx * dx + dy * dy).sqrt();
                if (36.0..=40.0).contains(&rr) && dy.atan2(dx).to_degrees().abs() > 12.0 {
                    doc.layers[0].pixels.set(x, y, paint_core::pixel::from_rgba8([0, 0, 0, 255]));
                }
            }
        }
        for y in 50..80 {
            for x in 70..90 {
                doc.layers[0].pixels.set(x, y, paint_core::pixel::from_rgba8([10, 90, 200, 180]));
            }
        }
        let pts = [[5.0, 4.0], [167.0, 4.0], [167.0, 124.0], [5.0, 124.0]];
        (doc, pts.to_vec())
    }

    #[test]
    fn gpu_bits_commit_matches_cpu_bytes() {
        let Some(g) = gpu() else {
            println!("GPU недоступен — пропуск");
            return;
        };
        for gap in [0u32, 1, 2, 3, 6, 10, 20, 40] {
            let (mut cpu_doc, pts) = parity_doc();
            let (mut gpu_doc, _) = parity_doc();
            let opts = EncloseFillOptions { refer: ReferMode::Active, close_gap: gap, ..Default::default() };
            let cpu_keys = build_and_commit_with_data(&mut cpu_doc, &[0], &pts, [220, 40, 10], &opts, |b, w, h, gp| {
                let _ = (w, h);
                paint_core::enclose_fill::ClosedMask::Bytes(close_barrier_cpu(b, w, h, gp))
            });
            let gpu_keys = build_and_commit_with_data(&mut gpu_doc, &[0], &pts, [220, 40, 10], &opts, |b, w, h, gp| {
                g.close_bits(b, w, h, gp).expect("GPU close_bits")
            });
            assert_eq!(cpu_keys, gpu_keys, "gap={gap} keys");
            let ta = &cpu_doc.layers[0].pixels.tiles;
            let tb = &gpu_doc.layers[0].pixels.tiles;
            assert_eq!(ta.len(), tb.len(), "gap={gap} tile count");
            for (k, va) in ta {
                let vb = tb.get(k).unwrap_or_else(|| panic!("gap={gap} tile {k:?} missing"));
                assert!(va.0 == vb.0, "gap={gap} tile {k:?} pixels differ");
            }
        }
    }

    fn probe_case(size: u32, gap: u32, iters: usize, use_gpu: bool) -> (f32, f32, f32) {
        let mut doc = Document::new(size, size);
        let cx = size as f64 * 0.5;
        let rad = size as f64 * 0.35;
        for y in 0..size {
            for x in 0..size {
                let dx = x as f64 + 0.5 - cx;
                let dy = y as f64 + 0.5 - cx;
                let rr = (dx * dx + dy * dy).sqrt();
                if (rr - rad).abs() <= 2.0 && dy.atan2(dx).to_degrees().abs() > 4.0 {
                    doc.layers[0].pixels.set(x as i32, y as i32, paint_core::pixel::from_rgba8([0, 0, 0, 255]));
                }
            }
        }
        let pts = [[10.0, 10.0], [size as f64 - 10.0, 10.0], [size as f64 - 10.0, size as f64 - 10.0], [10.0, size as f64 - 10.0]];
        let opts = EncloseFillOptions { refer: ReferMode::Active, close_gap: gap, ..Default::default() };
        let g = if use_gpu { gpu() } else { None };
        let mut times = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t = std::time::Instant::now();
            let res = if let Some(dev) = &g {
                let keys = build_and_commit_with_data(&mut doc, &[0], &pts, [255, 0, 0], &opts, |b, w, h, gap| {
                    dev.close_bits(b, w, h, gap)
                        .unwrap_or_else(|| paint_core::enclose_fill::ClosedMask::Bytes(close_barrier_cpu(b, w, h, gap)))
                });
                !keys.is_empty()
            } else {
                let res = build_coverage_cpu(&doc, &[0], &pts, &opts);
                let Some((rect, cov)) = res else { panic!("no coverage") };
                let _ = commit_coverage(&mut doc, &[0], rect, &cov, [255, 0, 0], &opts);
                true
            };
            let _ = res;
            times.push(t.elapsed().as_secs_f32() * 1000.0);
            doc.undo();
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p50 = times[times.len() / 2];
        let p95 = times[(times.len() * 95 / 100).min(times.len() - 1)];
        let max = *times.last().unwrap();
        (p50, p95, max)
    }

    #[test]
    #[ignore]
    fn stage_probe() {
        use paint_core::enclose_fill::{extract_barrier, finish_coverage, prepare_work};
        let g = gpu();
        for (size, gap) in [(800u32, 10u32), (2000, 20), (4096, 40)] {
            let mut doc = Document::new(size, size);
            let cx = size as f64 * 0.5;
            let rad = size as f64 * 0.35;
            for y in 0..size {
                for x in 0..size {
                    let dx = x as f64 + 0.5 - cx;
                    let dy = y as f64 + 0.5 - cx;
                    let rr = (dx * dx + dy * dy).sqrt();
                    if (rr - rad).abs() <= 2.0 && dy.atan2(dx).to_degrees().abs() > 4.0 {
                        doc.layers[0].pixels.set(x as i32, y as i32, paint_core::pixel::from_rgba8([0, 0, 0, 255]));
                    }
                }
            }
            let pts = [[10.0, 10.0], [size as f64 - 10.0, 10.0], [size as f64 - 10.0, size as f64 - 10.0], [10.0, size as f64 - 10.0]];
            let opts = EncloseFillOptions { refer: ReferMode::Active, close_gap: gap, ..Default::default() };
            let t0 = std::time::Instant::now();
            let work = prepare_work(&doc, &[0], &pts, &opts).unwrap();
            let t1 = std::time::Instant::now();
            let (barrier, soft) = extract_barrier(&work, opts.anti_alias);
            let t2 = std::time::Instant::now();
            let closed = if let Some(dev) = &g {
                dev.close(&barrier, work.rect.w, work.rect.h, gap as usize).unwrap_or_else(|| close_barrier_cpu(&barrier, work.rect.w, work.rect.h, gap as usize))
            } else {
                close_barrier_cpu(&barrier, work.rect.w, work.rect.h, gap as usize)
            };
            let t3 = std::time::Instant::now();
            let cov = finish_coverage(&work, &barrier, &soft, &closed, &opts);
            let t4 = std::time::Instant::now();
            let _ = commit_coverage(&mut doc, &[0], work.rect, &cov, [255, 0, 0], &opts);
            let t5 = std::time::Instant::now();
            println!("stage {size}: prep={:.1} barrier={:.1} close={:.1} finish={:.1} commit={:.1} total={:.1} ms",
                (t1-t0).as_secs_f32()*1000.0, (t2-t1).as_secs_f32()*1000.0, (t3-t2).as_secs_f32()*1000.0,
                (t4-t3).as_secs_f32()*1000.0, (t5-t4).as_secs_f32()*1000.0, (t5-t0).as_secs_f32()*1000.0);
        }
    }

    #[test]
    #[ignore]
    fn perf_probe() {
        let use_gpu = gpu().is_some();
        println!("GPU: {use_gpu}");
        // прогрев
        let _ = probe_case(800, 10, 5, use_gpu);
        for (size, gap, iters) in [(800u32, 10u32, 80usize), (2000, 20, 40), (4096, 40, 20)] {
            let (p50, p95, max) = probe_case(size, gap, iters, use_gpu);
            println!("enclose {size}x{size} gap={gap}: p50={p50:.2} ms p95={p95:.2} ms max={max:.2} ms");
        }
    }
}