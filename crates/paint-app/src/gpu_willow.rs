//! «Листок» (lasso fill) на видеокарте.
//!
//! Как в C3: при нажатии пиксели слоя целиком уходят в кэш видеопамяти (атлас 64-пиксельных
//! плиток). Обводка превращается в треугольники и рисуется в маску на GPU; заливка считается
//! там же и возвращает готовые плитки в слой для показа. Процессор не интерполирует пиксели —
//! только принимает готовые u16. Запись в историю — одна, при отпускании (или смене инструмента).

use eframe::wgpu;
use eframe::wgpu::util::DeviceExt;
use eframe::egui::Vec2;
use paint_core::pixel::Px;
use paint_core::tile::{ColorMap, Key, Tile};
use paint_core::Document;
use std::collections::HashMap;
use std::sync::Arc;

const TILE: i32 = 64;
const TILE_LEN: usize = 4096;
const MAX_SLOTS: u32 = 4096;
/// Плиток за один проход: буфер результата 16 МБ, а не сотни.
const CHUNK: usize = 256;

const SHADER: &str = r#"
struct V {
    cv: vec4<f32>,
};

@group(0) @binding(0) var<uniform> v: V;

@vertex
fn vs(@location(0) p: vec2<f32>) -> @builtin(position) vec4<f32> {
    return vec4<f32>(p.x / v.cv.x * 2.0 - 1.0, 1.0 - p.y / v.cv.y * 2.0, 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 1.0);
}

struct U {
    // canvas w, h, tiles x, tiles y
    cv: vec4<u32>,
    // straight rgb, alpha
    color: vec4<f32>,
    // opacity, aa (0/1), unused, unused
    pr: vec4<f32>,
    // slots per row, unused, unused, unused
    at: vec4<u32>,
};

fn atlas_xy(u: U, slot: u32, local: vec2<i32>) -> vec2<i32> {
    return vec2<i32>(i32(slot % u.at.x) * 64 + local.x, i32(slot / u.at.x) * 64 + local.y);
}

@group(0) @binding(0) var atlas: texture_2d<u32>;
@group(0) @binding(1) var<storage, read> table: array<u32>;
@group(0) @binding(2) var mask: texture_2d<f32>;
@group(0) @binding(3) var<storage, read> tiles: array<vec2<u32>>;
@group(0) @binding(4) var<storage, read_write> out_px: array<vec4<u32>>;
@group(0) @binding(5) var<uniform> u: U;

fn source_px(g: vec2<i32>) -> vec4<f32> {
    if (g.x < 0 || g.y < 0 || g.x >= i32(u.cv.x) || g.y >= i32(u.cv.y)) { return vec4<f32>(0.0); }
    let t = vec2<u32>(u32(g.x) / 64u, u32(g.y) / 64u);
    let s = table[t.y * u.cv.z + t.x];
    if (s == 0xffffffffu) { return vec4<f32>(0.0); }
    let v = textureLoad(atlas, atlas_xy(u, s, vec2<i32>(i32(u32(g.x) % 64u), i32(u32(g.y) % 64u))), 0);
    return vec4<f32>(f32(v.x), f32(v.y), f32(v.z), f32(v.w)) * (1.0 / 32768.0);
}

@compute @workgroup_size(8, 8, 1)
fn paint(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let ti = w.x;
    let key = tiles[ti];
    let local = vec2<i32>(i32(l.x + w.y * 8u), i32(l.y + w.z * 8u));
    let g = vec2<i32>(i32(key.x), i32(key.y)) * 64 + local;
    let dst = ti * 4096u + u32(local.y * 64 + local.x);
    if (g.x < 0 || g.y < 0 || g.x >= i32(u.cv.x) || g.y >= i32(u.cv.y)) {
        out_px[dst] = vec4<u32>(0u);
        return;
    }
    var m = textureLoad(mask, g, 0).r;
    if (u.pr.y < 0.5) { m = select(0.0, 1.0, m >= 0.5); }
    let src = source_px(g);
    let a = clamp(u.color.w * u.pr.x * m, 0.0, 1.0);
    var c = vec4<f32>(u.color.xyz * a, a) + src * (1.0 - a);
    c = clamp(c, vec4<f32>(0.0), vec4<f32>(1.0));
    c = vec4<f32>(min(c.x, c.w), min(c.y, c.w), min(c.z, c.w), c.w);
    out_px[dst] = vec4<u32>(
        u32(round(c.x * 32768.0)), u32(round(c.y * 32768.0)),
        u32(round(c.z * 32768.0)), u32(round(c.w * 32768.0)));
}
"#;

struct LayerCache {
    path: Vec<usize>,
    original: ColorMap,
}

pub struct Session {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    slots_row: u32,
    grid: [u32; 2],
    canvas: [u32; 2],
    atlas: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    table: wgpu::Buffer,
    slots: HashMap<Key, u32>,
    next_slot: u32,
    mask_view: wgpu::TextureView,
    mask_resolved_view: wgpu::TextureView,
    mask_stencil_view: wgpu::TextureView,
    cover: wgpu::Buffer,
    mask_uniform: wgpu::Buffer,
    render_layout: wgpu::BindGroupLayout,
    stencil_pipeline: wgpu::RenderPipeline,
    union_pipeline: wgpu::RenderPipeline,
    cover_pipeline: wgpu::RenderPipeline,
    /// Замкнутый контур: сплошной веер; иначе — чётность пересечений.
    fill_closed: bool,
    paint_layout: wgpu::BindGroupLayout,
    paint_pipeline: wgpu::ComputePipeline,
    layer: LayerCache,
    /// Маска уже содержит предыдущие треугольники обводки.
    mask_ready: bool,
    /// Сколько точек обводки уже превращено в треугольники.
    drawn_points: usize,
    pub mark: u64,
    pub tab: usize,
    pub changed: bool,
}

fn storage(read_only: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None }
}

fn bind_entry(binding: u32, ty: wgpu::BindingType, stages: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: stages, ty, count: None }
}

fn texture(device: &wgpu::Device, width: u32, height: u32, format: wgpu::TextureFormat, sample_count: u32, usage: wgpu::TextureUsages, label: &str) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

impl Session {
    pub fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>, doc: &Document, path: Vec<usize>, pixels: ColorMap, tab: usize) -> Result<Self, String> {
        let grid = [doc.width.div_ceil(TILE as u32), doc.height.div_ceil(TILE as u32)];
        let limit = device.limits().max_texture_dimension_2d;
        if doc.width > limit || doc.height > limit {
            return Err("Холст слишком велик для листка на этой видеокарте".into());
        }
        let span = if grid[0] * grid[1] <= 1024 { 2048 } else { 4096 };
        let slots_row = span / 64;
        let max_slots = slots_row * slots_row;
        if grid[0] * grid[1] > max_slots || max_slots > MAX_SLOTS {
            return Err("Слишком много плиток для листка (больше 16 млн точек)".into());
        }

        device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let atlas = texture(&device, span, span, wgpu::TextureFormat::Rgba16Uint, 1, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, "willow_atlas");
        let atlas_view = atlas.create_view(&Default::default());
        let mut table = vec![u32::MAX; (grid[0] * grid[1]) as usize];
        let mut slots = HashMap::new();
        let mut slot = 0u32;
        for (key, tile) in &pixels.tiles {
            if key.0 < 0 || key.1 < 0 || key.0 as u32 >= grid[0] || key.1 as u32 >= grid[1] {
                continue;
            }
            let s = slot;
            slot += 1;
            slots.insert(*key, s);
            table[(key.1 as u32 * grid[0] + key.0 as u32) as usize] = s;
            let origin = wgpu::Origin3d { x: (s % slots_row) * 64, y: (s / slots_row) * 64, z: 0 };
            let bytes = unsafe { std::slice::from_raw_parts(tile.0.as_ptr() as *const u8, TILE_LEN * 8) };
            queue.write_texture(
                wgpu::ImageCopyTexture { texture: &atlas, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                bytes,
                wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(64 * 8), rows_per_image: None },
                wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            );
        }
        let table_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("willow_table"),
            contents: &table.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        let mask = texture(&device, doc.width, doc.height, wgpu::TextureFormat::R8Unorm, 4, wgpu::TextureUsages::RENDER_ATTACHMENT, "willow_mask_msaa");
        let mask_view = mask.create_view(&Default::default());
        let mask_resolved = texture(&device, doc.width, doc.height, wgpu::TextureFormat::R8Unorm, 1, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT, "willow_mask");
        let mask_resolved_view = mask_resolved.create_view(&Default::default());
        // Трафарет хранит чётность треугольников: каждая грань переворачивает бит. Так
        // самопересечение обводки даёт «щель» (чётность), как even-odd в C3, а не сплошную
        // заливку веера.
        let mask_stencil = texture(&device, doc.width, doc.height, wgpu::TextureFormat::Depth24PlusStencil8, 4, wgpu::TextureUsages::RENDER_ATTACHMENT, "willow_mask_stencil");
        let mask_stencil_view = mask_stencil.create_view(&Default::default());
        let cover = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("willow_cover"),
            contents: &[
                0.0f32, 0.0, doc.width as f32, 0.0, doc.width as f32, doc.height as f32,
                0.0, 0.0, doc.width as f32, doc.height as f32, 0.0, doc.height as f32,
            ].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
            usage: wgpu::BufferUsages::VERTEX,
        });

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("gpu_willow"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let render_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("willow_render"),
            entries: &[bind_entry(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, wgpu::ShaderStages::VERTEX)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("willow_render"), bind_group_layouts: &[&render_layout], push_constant_ranges: &[] });
        let vertex = wgpu::VertexState {
            module: &module,
            entry_point: "vs",
            compilation_options: Default::default(),
            buffers: &[wgpu::VertexBufferLayout {
                array_stride: 8,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x2],
            }],
        };
        let stencil_faces = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Always,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Invert,
        };
        let union_faces = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Always,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Replace,
        };
        let cover_faces = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::NotEqual,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Keep,
        };
        let depth_stencil = |faces: wgpu::StencilFaceState, write_mask: u32| wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth24PlusStencil8,
            depth_write_enabled: false,
            depth_compare: wgpu::CompareFunction::Always,
            stencil: wgpu::StencilState {
                front: faces,
                back: faces,
                read_mask: 0xFF,
                write_mask,
            },
            bias: Default::default(),
        };
        let stencil_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("willow_stencil"),
            layout: Some(&pipeline_layout),
            vertex: vertex.clone(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "fs",
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::R8Unorm, blend: None, write_mask: wgpu::ColorWrites::empty() })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
            depth_stencil: Some(depth_stencil(stencil_faces, 0xFF)),
            multisample: wgpu::MultisampleState { count: 4, mask: !0, alpha_to_coverage_enabled: false },
            multiview: None,
            cache: None,
        });
        let union_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("willow_union"),
            layout: Some(&pipeline_layout),
            vertex: vertex.clone(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "fs",
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::R8Unorm, blend: None, write_mask: wgpu::ColorWrites::empty() })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
            depth_stencil: Some(depth_stencil(union_faces, 0xFF)),
            multisample: wgpu::MultisampleState { count: 4, mask: !0, alpha_to_coverage_enabled: false },
            multiview: None,
            cache: None,
        });
        let cover_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("willow_cover"),
            layout: Some(&pipeline_layout),
            vertex,
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "fs",
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::R8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
            depth_stencil: Some(depth_stencil(cover_faces, 0)),
            multisample: wgpu::MultisampleState { count: 4, mask: !0, alpha_to_coverage_enabled: false },
            multiview: None,
            cache: None,
        });

        let t2u = |binding| bind_entry(binding, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Uint, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, wgpu::ShaderStages::COMPUTE);
        let t2f = |binding| bind_entry(binding, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, wgpu::ShaderStages::COMPUTE);
        let uni = |binding| bind_entry(binding, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, wgpu::ShaderStages::COMPUTE);
        let paint_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("willow_paint"),
            entries: &[t2u(0), bind_entry(1, storage(true), wgpu::ShaderStages::COMPUTE), t2f(2), bind_entry(3, storage(true), wgpu::ShaderStages::COMPUTE), bind_entry(4, storage(false), wgpu::ShaderStages::COMPUTE), uni(5)],
        });
        let paint_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("willow_paint"), bind_group_layouts: &[&paint_layout], push_constant_ranges: &[] });
        let paint_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some("willow_paint"), layout: Some(&paint_pl), module: &module, entry_point: "paint", compilation_options: Default::default(), cache: None });

        let mask_uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("willow_mask_u"),
            contents: &[doc.width as f32, doc.height as f32, 0.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        let session = Self {
            device, queue, slots_row, grid, canvas: [doc.width, doc.height], atlas, atlas_view, table: table_buf, slots, next_slot: slot,
            mask_view, mask_resolved_view, mask_stencil_view, cover, mask_uniform, render_layout, stencil_pipeline, union_pipeline, cover_pipeline, paint_layout, paint_pipeline,
            fill_closed: true,
            layer: LayerCache { path, original: pixels }, mask_ready: false, drawn_points: 0, mark: doc.history_mark(), tab, changed: false,
        };
        let device = session.device.clone();
        let (e1, e2) = (pollster::block_on(device.pop_error_scope()), pollster::block_on(device.pop_error_scope()));
        if let Some(e) = e2.iter().chain(&e1).next() {
            return Err(format!("Листок недоступен: {e}"));
        }
        Ok(session)
    }

    fn ensure(&mut self, keys: &[Key]) -> Result<(), String> {
        for key in keys {
            if self.slots.contains_key(key) {
                continue;
            }
            if self.next_slot >= MAX_SLOTS {
                return Err("Слишком много плиток для листка".into());
            }
            let s = self.next_slot;
            self.next_slot += 1;
            self.slots.insert(*key, s);
            let index = (key.1 as u32 * self.grid[0] + key.0 as u32) as usize;
            self.queue.write_buffer(&self.table, (index * 4) as u64, &s.to_le_bytes());
            let zeros = vec![0u8; TILE_LEN * 8];
            let origin = wgpu::Origin3d { x: (s % self.slots_row) * 64, y: (s / self.slots_row) * 64, z: 0 };
            self.queue.write_texture(
                wgpu::ImageCopyTexture { texture: &self.atlas, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                &zeros,
                wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(64 * 8), rows_per_image: None },
                wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            );
        }
        Ok(())
    }

    fn tile_bounds(x0: f32, y0: f32, x1: f32, y1: f32, grid: [u32; 2]) -> [i32; 4] {
        let tx0 = ((x0 - 2.0).floor() as i32).div_euclid(TILE).clamp(0, grid[0] as i32 - 1);
        let ty0 = ((y0 - 2.0).floor() as i32).div_euclid(TILE).clamp(0, grid[1] as i32 - 1);
        let tx1 = ((x1 + 2.0).ceil() as i32).div_euclid(TILE).clamp(0, grid[0] as i32 - 1);
        let ty1 = ((y1 + 2.0).ceil() as i32).div_euclid(TILE).clamp(0, grid[1] as i32 - 1);
        [tx0, ty0, tx1, ty1]
    }

    fn points_bounds(points: &[Vec2]) -> Option<(f32, f32, f32, f32)> {
        if points.len() < 3 {
            return None;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in points {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        Some((x0, y0, x1, y1))
    }

    pub(crate) fn preview(&mut self, doc: &mut Document, points: &[Vec2], color: [f32; 3], opacity: f32, aa: bool, closed: bool) -> Result<Vec<Key>, String> {
        if points.len() < 3 {
            return Ok(Vec::new());
        }
        if closed != self.fill_closed {
            self.fill_closed = closed;
            self.mask_ready = false;
            self.drawn_points = 0;
        }
        // Обводка: веер треугольников в порядке точек (как c2LassoFan в C3). Маска живёт
        // в видеопамяти между движениями: каждый шаг дописывает только новые треугольники.
        let full = !self.mask_ready || points.len() < self.drawn_points;
        let start = if full { 1 } else { self.drawn_points.saturating_sub(1) };
        let mut vertices: Vec<[f32; 2]> = Vec::with_capacity((points.len().saturating_sub(start)) * 3);
        for i in start..points.len() - 1 {
            vertices.extend_from_slice(&[
                [points[0].x, points[0].y],
                [points[i].x, points[i].y],
                [points[i + 1].x, points[i + 1].y],
            ]);
        }
        if vertices.is_empty() {
            self.drawn_points = points.len();
            return Ok(Vec::new());
        }
        let (bx0, by0, bx1, by1) = if full {
            Self::points_bounds(points).unwrap_or((0.0, 0.0, 0.0, 0.0))
        } else {
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for v in &vertices {
                x0 = x0.min(v[0]);
                y0 = y0.min(v[1]);
                x1 = x1.max(v[0]);
                y1 = y1.max(v[1]);
            }
            (x0, y0, x1, y1)
        };
        let [tx0, ty0, tx1, ty1] = Self::tile_bounds(bx0, by0, bx1, by1, self.grid);
        let tiles: Vec<Key> = (ty0..=ty1).flat_map(|y| (tx0..=tx1).map(move |x| (x, y))).collect();
        self.ensure(&tiles)?;
        let vb = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("willow_vertices"), contents: &vertices.iter().flat_map(|p| [p[0].to_le_bytes(), p[1].to_le_bytes()]).flatten().collect::<Vec<u8>>(), usage: wgpu::BufferUsages::VERTEX });
        let render_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("willow_render"),
            layout: &self.render_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: self.mask_uniform.as_entire_binding() }],
        });

        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("willow_mask"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.mask_view,
                    resolve_target: Some(&self.mask_resolved_view),
                    ops: wgpu::Operations {
                        // Маску каждый кадр собираем заново из трафарета; трафарет хранит
                        // накопленную чётность и очищается только в начале штриха.
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.mask_stencil_view,
                    depth_ops: Some(wgpu::Operations {
                        load: if full { wgpu::LoadOp::Clear(1.0) } else { wgpu::LoadOp::Load },
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: Some(wgpu::Operations {
                        load: if full { wgpu::LoadOp::Clear(0) } else { wgpu::LoadOp::Load },
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            // «Замкнутый контур» (галка) — сплошная заливка веером, как в самой первой версии.
            // Без галки — чётность самопересечений (even-odd), как interlace в C3.
            let (fill_pipeline, fill_reference) = if closed {
                (&self.union_pipeline, 1)
            } else {
                (&self.stencil_pipeline, 0)
            };
            pass.set_stencil_reference(fill_reference);
            pass.set_pipeline(fill_pipeline);
            pass.set_bind_group(0, &render_bg, &[]);
            pass.set_vertex_buffer(0, vb.slice(..));
            pass.draw(0..vertices.len() as u32, 0..1);
            // Сплошной прямоугольник холста: цвет остаётся там, где трафарет непустой.
            pass.set_stencil_reference(0);
            pass.set_pipeline(&self.cover_pipeline);
            pass.set_vertex_buffer(0, self.cover.slice(..));
            pass.draw(0..6, 0..1);
        }
        self.queue.submit(Some(enc.finish()));
        self.mask_ready = true;
        self.drawn_points = points.len();

        let mut keys = Vec::with_capacity(tiles.len());
        for chunk in tiles.chunks(CHUNK) {
            self.ensure(chunk)?;
            let list = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("willow_tiles"),
                contents: &chunk.iter().flat_map(|k| [k.0 as u32, k.1 as u32]).flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
                usage: wgpu::BufferUsages::STORAGE,
            });
            let byte_len = chunk.len() as u64 * TILE_LEN as u64 * 16;
            let out = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("willow_out"), size: byte_len, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false });
            let read = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("willow_read"), size: byte_len, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let u = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("willow_u"), contents: &self.uniform_bytes(color, opacity, aa), usage: wgpu::BufferUsages::UNIFORM });
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("willow_paint"),
                layout: &self.paint_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.atlas_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: self.table.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.mask_resolved_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: list.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: out.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: u.as_entire_binding() },
                ],
            });
            let mut enc = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.paint_pipeline);
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(chunk.len() as u32, 8, 8);
            }
            enc.copy_buffer_to_buffer(&out, 0, &read, 0, byte_len);
            let sub = self.queue.submit(Some(enc.finish()));
            self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            let slice = read.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r.is_ok()); });
            self.device.poll(wgpu::Maintain::Wait);
            if !rx.recv().unwrap_or(false) {
                return Err("Не удалось прочитать результат листка".into());
            }
            {
                let data = slice.get_mapped_range();
                let Some(layer) = doc.layer_mut(&self.layer.path) else { read.unmap(); continue };
                for (ti, key) in chunk.iter().enumerate() {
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
        }
        self.changed = true;
        Ok(keys)
    }

    fn uniform_bytes(&self, color: [f32; 3], opacity: f32, aa: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        for v in [self.canvas[0], self.canvas[1], self.grid[0], self.grid[1]] { out.extend_from_slice(&v.to_le_bytes()); }
        for v in [color[0], color[1], color[2], 1.0f32] { out.extend_from_slice(&v.to_le_bytes()); }
        for v in [opacity, if aa { 1.0f32 } else { 0.0 }, 0.0f32, 0.0f32] { out.extend_from_slice(&v.to_le_bytes()); }
        for v in [self.slots_row, 0u32, 0, 0] { out.extend_from_slice(&v.to_le_bytes()); }
        out
    }

    pub fn path(&self) -> &[usize] { &self.layer.path }

    /// После записи истории: начало следующего штриха — уже сохранённые пиксели.
    /// Обновляем только тронутые плитки в атласе, чтобы не копировать весь слой.
    pub fn rebase(&mut self, doc: &Document, keys: &[Key]) {
        let Some(current) = doc.layer(&self.layer.path) else { return };
        for key in keys {
            if key.0 < 0 || key.1 < 0 || key.0 as u32 >= self.grid[0] || key.1 as u32 >= self.grid[1] {
                continue;
            }
            let index = (key.1 as u32 * self.grid[0] + key.0 as u32) as u64 * 4;
            match current.pixels.tiles.get(key) {
                Some(tile) => {
                    self.layer.original.tiles.insert(*key, tile.clone());
                    let Some(&slot) = self.slots.get(key) else { continue };
                    let origin = wgpu::Origin3d { x: (slot % self.slots_row) * 64, y: (slot / self.slots_row) * 64, z: 0 };
                    let bytes = unsafe { std::slice::from_raw_parts(tile.0.as_ptr() as *const u8, TILE_LEN * 8) };
                    self.queue.write_texture(
                        wgpu::ImageCopyTexture { texture: &self.atlas, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                        bytes,
                        wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(64 * 8), rows_per_image: None },
                        wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                    );
                    self.queue.write_buffer(&self.table, index, &slot.to_le_bytes());
                }
                None => {
                    self.layer.original.tiles.remove(key);
                    let Some(&slot) = self.slots.get(key) else { continue };
                    let origin = wgpu::Origin3d { x: (slot % self.slots_row) * 64, y: (slot / self.slots_row) * 64, z: 0 };
                    let zeros = vec![0u8; TILE_LEN * 8];
                    self.queue.write_texture(
                        wgpu::ImageCopyTexture { texture: &self.atlas, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                        &zeros,
                        wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(64 * 8), rows_per_image: None },
                        wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                    );
                    self.queue.write_buffer(&self.table, index, &u32::MAX.to_le_bytes());
                }
            }
        }
        self.mark = doc.history_mark();
        self.changed = false;
        self.mask_ready = false;
        self.drawn_points = 0;
    }

    pub fn commit_changes(&self, doc: &Document) -> Vec<(Vec<usize>, Vec<(Key, Option<Tile<Px>>)>)> {
        let Some(current) = doc.layer(&self.layer.path) else { return Vec::new() };
        let mut keys: Vec<Key> = current.pixels.tiles.keys().copied().collect();
        keys.extend(self.layer.original.tiles.keys().copied());
        keys.sort_unstable();
        keys.dedup();
        let mut tiles = Vec::new();
        for key in keys {
            let now = current.pixels.tiles.get(&key);
            let before = self.layer.original.tiles.get(&key);
            if now != before {
                tiles.push((key, before.cloned()));
            }
        }
        if tiles.is_empty() { Vec::new() } else { vec![(self.layer.path.clone(), tiles)] }
    }

}
