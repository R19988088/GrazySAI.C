//! Поле «线条强化» на видеокарте (только показ). Ядро — 1077 смещений на пиксель:
//! на процессоре плитка стоит ~10 мс, при штрихе это видимая задержка. Шейдер считает
//! то же поле (те же веса и та же формула), поэтому картинка совпадает с процессорной
//! в пределах точности f32.
//!
//! `paint-core` не зависит от wgpu: он зовёт [`LineArtFieldGpu`], реализацию ставит окно
//! через `paint_core::document::set_line_art_field_gpu`. Любая неудача — `None`, считает
//! процессор. Сведение в файл всегда считает процессор.
//!
//! Пакетная схема: задания копятся в очереди, выделенный поток-диспетчер забирает их все
//! и считает одним проходом. Параметры всех заданий лежат в одном storage-буфере (слот по
//! 256 байт), поэтому на пачку создаётся ноль bind group'ов, а каждое семейство однотипных
//! заданий (одинаковые w, h, chunks) уходит на видеокарту ОДНИМ dispatch'ем: задания
//! раскладываются по оси X сетки. Раньше на 12 заданий было 12 dispatch'ей и 24 bind group.

use paint_core::document::LineArtFieldGpu;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use wgpu;

const CHROMA_SHADER: &str = r#"
struct Head {
    gx: u32, gy: u32, chunks: u32, n: u32,
    slot0: u32, pad0: u32, pad1: u32, pad2: u32,
};
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> taps: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> params: array<vec4<u32>>;
@group(0) @binding(4) var<uniform> head: Head;

var<private> g_dims: vec4<i32>;    // pw, ph, pad, 0
var<private> g_origin: vec4<i32>;  // kx, ky, cw, ch
var<private> g_p1: vec4<f32>;      // corner, blur, paper_r, paper_g
var<private> g_paper_b: f32;
var<private> g_src_base: u32;
var<private> g_out_base: u32;

fn luma(v: vec3<f32>) -> f32 { return 0.299 * v.r + 0.587 * v.g + 0.114 * v.b; }

fn sample(ax: i32, ay: i32) -> vec3<f32> {
    let cw = max(g_origin.z, 1);
    let ch = max(g_origin.w, 1);
    let x = clamp(ax, 0, cw - 1);
    let y = clamp(ay, 0, ch - 1);
    let px = x + g_dims.z - g_origin.x;
    let py = y + g_dims.z - g_origin.y;
    if (px < 0 || py < 0 || px >= g_dims.x || py >= g_dims.y) {
        return vec3<f32>(g_p1.z, g_p1.w, g_paper_b);
    }
    let p = src[g_src_base + u32(py * g_dims.x + px)];
    if (p.a <= 1e-6) { return vec3<f32>(g_p1.z, g_p1.w, g_paper_b); }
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
    let wi = id.x / 16u;
    let tx = id.x % 16u;
    let job = wi / head.gx;
    if (job >= head.n) { return; }
    let wx = wi - job * head.gx;
    let x = i32(wx * 16u + tx);
    let y = i32(id.y);
    let slot = head.slot0 + job;
    let dims = bitcast<vec4<i32>>(params[slot * 16u]);
    let origin = bitcast<vec4<i32>>(params[slot * 16u + 1u]);
    let p0 = bitcast<vec4<f32>>(params[slot * 16u + 2u]);
    let p1 = bitcast<vec4<f32>>(params[slot * 16u + 3u]);
    let p2 = params[slot * 16u + 4u];
    let w = dims.x - 2 * dims.z;
    let h = dims.y - 2 * dims.z;
    if (x >= w || y >= h) { return; }
    g_dims = dims;
    g_origin = origin;
    g_p1 = p1;
    g_paper_b = bitcast<f32>(p2.x);
    g_src_base = p2.y;
    g_out_base = p2.z;
    let ax = origin.x + x;
    let ay = origin.y + y;
    let alpha = src[g_src_base + u32((y + dims.z) * dims.x + (x + dims.z))].a;
    let oi = u32(y * w + x);
    if (alpha <= 0.0) {
        out[g_out_base + oi] = vec4<f32>(0.0, 0.0, 0.0, 0.0);
        return;
    }
    let strength = p0.x;
    let edge_sharpen = p0.y;
    let cos = p0.z;
    let sin = p0.w;
    let corner_boost = p1.x;
    let dynamic_blur = p1.y;
    let base_offset = max(strength / 100.0 * 48.0, 0.25);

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
    let cw = max(origin.z, 1);
    let ch = max(origin.w, 1);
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
    out[g_out_base + oi] = vec4<f32>(rgb.r * alpha, rgb.g * alpha, rgb.b * alpha, alpha);
}
"#;

const DETAILS_LUMA_SHADER: &str = r#"
struct Head {
    gx: u32, gy: u32, chunks: u32, n: u32,
    slot0: u32, pad0: u32, pad1: u32, pad2: u32,
};
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> taps: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<storage, read> params: array<vec4<u32>>;
@group(0) @binding(4) var<uniform> head: Head;

fn luma(v: vec3<f32>) -> f32 { return 0.2126 * v.r + 0.7152 * v.g + 0.0722 * v.b; }

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let wi = id.x / 8u;
    let tx = id.x % 8u;
    let job = wi / head.gx;
    if (job >= head.n) { return; }
    let wx = wi - job * head.gx;
    let x = i32(wx * 8u + tx);
    let y = i32(id.y);
    let slot = head.slot0 + job;
    let dims = bitcast<vec4<i32>>(params[slot * 16u]);
    let origin = bitcast<vec4<i32>>(params[slot * 16u + 1u]);
    let center = bitcast<vec4<f32>>(params[slot * 16u + 3u]);
    let info = params[slot * 16u + 4u];
    let lum_info = params[slot * 16u + 5u];
    let pw = max(dims.x, 1);
    let ph = max(dims.y, 1);
    if (x >= pw || y >= ph) { return; }
    let cw = max(origin.z, 1);
    let ch = max(origin.w, 1);
    let ax = clamp(origin.x + x - dims.z, 0, cw - 1);
    let ay = clamp(origin.y + y - dims.z, 0, ch - 1);
    let lx = ax - origin.x + dims.z;
    let ly = ay - origin.y + dims.z;
    let paper = vec3<f32>(center.y, center.z, center.w);
    var v = luma(paper);
    if (lx >= 0 && ly >= 0 && lx < dims.x && ly < dims.y) {
        let p = src[info.x + u32(ly * dims.x + lx)];
        if (p.a > 1e-6) {
            v = luma(p.rgb / p.a);
        }
    }
    out[lum_info.x + u32(y * pw + x)] = v;
}
"#;

const DETAILS_SHADER: &str = r#"
struct Head {
    gx: u32, gy: u32, chunks: u32, n: u32,
    slot0: u32, pad0: u32, pad1: u32, pad2: u32,
};
@group(0) @binding(0) var<storage, read> src: array<f32>;
@group(0) @binding(1) var<storage, read> taps: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> params: array<vec4<u32>>;
@group(0) @binding(4) var<uniform> head: Head;

var<private> g_pw: i32;
var<private> g_pad: i32;
var<private> g_src_base: u32;
var<private> g_out_base: u32;
var<private> g_clarity_r: i32;
var<private> g_structure_r: i32;
var<private> g_far_clarity: i32;
var<private> g_far_structure: i32;

fn plane(cx: i32, cy: i32) -> f32 {
    return src[g_src_base + u32(cy * g_pw + cx)];
}

fn micro_at(cx: i32, cy: i32) -> f32 {
    let row0 = plane(cx - 1, cy - 1) + 2.0 * plane(cx, cy - 1) + plane(cx + 1, cy - 1);
    let row1 = plane(cx - 1, cy) + 2.0 * plane(cx, cy) + plane(cx + 1, cy);
    let row2 = plane(cx - 1, cy + 1) + 2.0 * plane(cx, cy + 1) + plane(cx + 1, cy + 1);
    return (row0 + 2.0 * row1 + row2) * 0.0625;
}

fn soft_coring(d: f32, tau: f32) -> f32 {
    let ad = abs(d);
    if (ad <= tau) { return d * ad / (2.0 * tau); }
    return select(-(ad - 0.5 * tau), ad - 0.5 * tau, d >= 0.0);
}

fn emboss_lighting(h_left: f32, h_right: f32, h_top: f32, h_bottom: f32) -> f32 {
    let dx = (h_right - h_left) * 4.0;
    let dy = (h_bottom - h_top) * 4.0;
    let inv_len = 1.0 / sqrt(dx * dx + dy * dy + 1.0);
    let light_len = sqrt(0.8 * 0.8 + 1.0);
    let dot = (dy * 0.8 + 1.0) * inv_len / light_len;
    return soft_coring(dot - 1.0 / light_len, 0.002);
}

fn blur_at(cx: i32, cy: i32, radius: i32, far: i32) -> f32 {
    let n = radius;
    let f = far;
    var s = plane(cx, cy) * 0.2;
    s += (plane(cx + n, cy) + plane(cx - n, cy) + plane(cx, cy + n) + plane(cx, cy - n)) * 0.1;
    s += (plane(cx + n, cy + n) + plane(cx + n, cy - n) + plane(cx - n, cy + n) + plane(cx - n, cy - n)) * 0.065;
    s += (plane(cx + f, cy) + plane(cx - f, cy) + plane(cx, cy + f) + plane(cx, cy - f)) * 0.055;
    s += (plane(cx + f, cy + f) + plane(cx + f, cy - f) + plane(cx - f, cy + f) + plane(cx - f, cy - f)) * 0.03;
    return s * (1.0 / 1.2);
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let wi = id.x / 8u;
    let tx = id.x % 8u;
    let job = wi / head.gx;
    if (job >= head.n) { return; }
    let wx = wi - job * head.gx;
    let x = i32(wx * 8u + tx);
    let y = i32(id.y);
    let slot = head.slot0 + job;
    let dims = bitcast<vec4<i32>>(params[slot * 16u]);
    let info = params[slot * 16u + 4u];
    g_pw = dims.x;
    g_pad = dims.z;
    g_src_base = info.x;
    g_out_base = info.y;
    g_clarity_r = max(i32(info.z), 1);
    g_structure_r = max(i32(info.w), 1);
    g_far_clarity = max(i32(floor(f32(g_clarity_r) * 1.5 + 0.5)), 1);
    g_far_structure = max(i32(floor(f32(g_structure_r) * 1.5 + 0.5)), 1);
    let w = g_pw - 2 * g_pad;
    let oi = u32(y * w + x);
    let cx = x + g_pad;
    let cy = y + g_pad;
    let micro_blur = micro_at(cx, cy);
    let emboss = emboss_lighting(micro_at(cx - 1, cy), micro_at(cx + 1, cy), micro_at(cx, cy - 1), micro_at(cx, cy + 1));
    let clarity_blur = blur_at(cx, cy, g_clarity_r, g_far_clarity);
    let structure_blur = blur_at(cx, cy, g_structure_r, g_far_structure);
    out[g_out_base + oi] = vec4<f32>(micro_blur, clarity_blur, structure_blur, emboss);
}
"#;
const DETAILS_FAST_SHADER: &str = r#"
struct Head {
    gx: u32, gy: u32, chunks: u32, n: u32,
    slot0: u32, pad0: u32, pad1: u32, pad2: u32,
};
@group(0) @binding(0) var<storage, read> src: array<f32>;
@group(0) @binding(1) var<storage, read> taps: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> params: array<vec4<u32>>;
@group(0) @binding(4) var<uniform> head: Head;

// Рабочая группа 16×16 потоков считает блок 16×16 пикселей (по пикселю на поток)
// и один раз загружает в общую память область с запасом: (16+2p)^2 <= 56^2 = 3136.
// Вход — уже готовая плоскость яркости (вчетверо меньше байт, чем RGBA).
var<workgroup> sh: array<f32, 3136>;

fn sh_at(x: i32, y: i32, s: i32) -> f32 {
    return sh[u32(y * s + x)];
}

fn micro_sh(cx: i32, cy: i32, s: i32) -> f32 {
    let row0 = sh_at(cx - 1, cy - 1, s) + 2.0 * sh_at(cx, cy - 1, s) + sh_at(cx + 1, cy - 1, s);
    let row1 = sh_at(cx - 1, cy, s) + 2.0 * sh_at(cx, cy, s) + sh_at(cx + 1, cy, s);
    let row2 = sh_at(cx - 1, cy + 1, s) + 2.0 * sh_at(cx, cy + 1, s) + sh_at(cx + 1, cy + 1, s);
    return (row0 + 2.0 * row1 + row2) * 0.0625;
}

fn soft_coring_sh(d: f32, tau: f32) -> f32 {
    let ad = abs(d);
    if (ad <= tau) { return d * ad / (2.0 * tau); }
    return select(-(ad - 0.5 * tau), ad - 0.5 * tau, d >= 0.0);
}

fn emboss_lighting_sh(h_left: f32, h_right: f32, h_top: f32, h_bottom: f32) -> f32 {
    let dx = (h_right - h_left) * 4.0;
    let dy = (h_bottom - h_top) * 4.0;
    let inv_len = 1.0 / sqrt(dx * dx + dy * dy + 1.0);
    let light_len = sqrt(0.8 * 0.8 + 1.0);
    let dot = (dy * 0.8 + 1.0) * inv_len / light_len;
    return soft_coring_sh(dot - 1.0 / light_len, 0.002);
}

fn blur_sh(cx: i32, cy: i32, n: i32, f: i32, s: i32) -> f32 {
    var acc = sh_at(cx, cy, s) * 0.2;
    acc += (sh_at(cx + n, cy, s) + sh_at(cx - n, cy, s) + sh_at(cx, cy + n, s) + sh_at(cx, cy - n, s)) * 0.1;
    acc += (sh_at(cx + n, cy + n, s) + sh_at(cx + n, cy - n, s) + sh_at(cx - n, cy + n, s) + sh_at(cx - n, cy - n, s)) * 0.065;
    acc += (sh_at(cx + f, cy, s) + sh_at(cx - f, cy, s) + sh_at(cx, cy + f, s) + sh_at(cx, cy - f, s)) * 0.055;
    acc += (sh_at(cx + f, cy + f, s) + sh_at(cx + f, cy - f, s) + sh_at(cx - f, cy + f, s) + sh_at(cx - f, cy - f, s)) * 0.03;
    return acc * (1.0 / 1.2);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let wi = id.x / 16u;
    let tx = id.x % 16u;
    let job = wi / head.gx;
    if (job >= head.n) { return; }
    let wx = wi - job * head.gx;
    let ty = id.y % 16u;
    let wy = id.y / 16u;
    let bx = i32(wx * 16u);
    let by = i32(wy * 16u);
    let slot = head.slot0 + job;
    let dims = bitcast<vec4<i32>>(params[slot * 16u]);
    let info = params[slot * 16u + 4u];
    let pad = dims.z;
    let clarity_r = max(i32(info.z), 1);
    let structure_r = max(i32(info.w), 1);
    let far_c = max(i32(floor(f32(clarity_r) * 1.5 + 0.5)), 1);
    let far_s = max(i32(floor(f32(structure_r) * 1.5 + 0.5)), 1);
    let sw = 16 + 2 * pad;
    let area = sw * sw;
    let tid = i32(ty * 16u + tx);
    let pw_i = dims.x;
    var k = tid;
    loop {
        if (k >= area) { break; }
        let sx = k % sw;
        let sy = k / sw;
        sh[u32(k)] = src[info.x + u32((by + sy) * pw_i + (bx + sx))];
        k += 256;
    }
    workgroupBarrier();
    let out_x = bx + i32(tx);
    let out_y = by + i32(ty);
    let oi = u32(out_y * 64 + out_x);
    let scx = i32(tx) + pad;
    let scy = i32(ty) + pad;
    let micro_blur = micro_sh(scx, scy, sw);
    let emboss = emboss_lighting_sh(
        micro_sh(scx - 1, scy, sw),
        micro_sh(scx + 1, scy, sw),
        micro_sh(scx, scy - 1, sw),
        micro_sh(scx, scy + 1, sw),
    );
    let clarity_blur = blur_sh(scx, scy, clarity_r, far_c, sw);
    let structure_blur = blur_sh(scx, scy, structure_r, far_s, sw);
    out[info.y + oi] = vec4<f32>(micro_blur, clarity_blur, structure_blur, emboss);
}
"#;const SHADER: &str = r#"
struct Head {
    gx: u32, gy: u32, chunks: u32, n: u32,
    slot0: u32, pad0: u32, pad1: u32, pad2: u32,
};
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> taps: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<storage, read> params: array<vec4<u32>>;
@group(0) @binding(4) var<uniform> head: Head;

fn luma(c: vec3<f32>) -> f32 { return 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b; }

// Вклад одного смещения: та же формула, что в процессорном поле, без ветвлений —
// select'ы дают ровно те же значения на всех трёх ветках исходной формулы, но нет
// расхождения потоков в warp'е (иначе видеокарта гоняет обе ветки для всех).
fn contrib(cl: f32, c: vec3<f32>, nc: vec3<f32>, w: f32) -> f32 {
    let nl = luma(nc);
    let luma_term = abs(nl - cl) * 2.4;
    let d = nc - c;
    let chroma_sq = dot(d, d);
    let chroma = min(max(sqrt(chroma_sq) * 1.45, luma_term), 1.0);
    let mid = select(chroma, luma_term, chroma_sq * 2.1025 <= luma_term * luma_term * 0.9999);
    return select(mid, 1.0, luma_term >= 1.0) * w;
}

fn contrib_c(cl: f32, c: vec3<f32>, cx: i32, cy: i32, tx: i32, ty: i32, pw: i32, ph: i32, src_base: u32, w: f32) -> f32 {
    let nx = cx + tx;
    let ny = cy + ty;
    let inside = nx >= 0 && ny >= 0 && nx < pw && ny < ph;
    let kx = clamp(nx, 0, pw - 1);
    let ky = clamp(ny, 0, ph - 1);
    let nc = src[src_base + u32(ky * pw + kx)].rgb;
    return select(0.0, contrib(cl, c, nc, w), inside);
}

// Каждый поток считает 4 соседних пикселя по X: смещение кольца читается один раз на
// четверых, загрузки src идут подряд, четыре независимые цепочки прячут задержки sqrt.
// Задания одного размера и одной доли идут одним dispatch'ем: сетка по X растянута на
// все задания группы (head.gx рабочая группа на задание, 16 потоков × 4 пикселя = 64).
@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let wi = id.x / 16u;
    let tx = id.x % 16u;
    let job = wi / head.gx;
    if (job >= head.n) { return; }
    let wx = wi - job * head.gx;
    let x0 = i32(wx * 64u + tx * 4u);
    let y = i32(id.y);
    let chunk = i32(id.z);
    let slot = head.slot0 + job;
    let a = params[slot * 16u];
    let b = params[slot * 16u + 1u];
    let c = params[slot * 16u + 2u];
    let d = params[slot * 16u + 3u];
    let pw = i32(a.x);
    let ph = i32(a.y);
    let ox = i32(a.z);
    let oy = i32(a.w);
    let w = i32(b.x);
    let h = i32(b.y);
    if (y >= h || x0 >= w) { return; }
    let count = i32(b.z);
    let per = i32(c.x);
    let k0 = chunk * per;
    let k1 = min(k0 + per, count);
    let src_base = c.z;
    let taps_base = c.w;
    let part_base = d.x;
    let store_base = part_base + u32(chunk) * u32(w * h) + u32(y * w + x0);
    let py = oy + y;
    let px = ox + x0;
    let x0c = clamp(px, 0, pw - 1);
    let x1c = clamp(px + 1, 0, pw - 1);
    let x2c = clamp(px + 2, 0, pw - 1);
    let x3c = clamp(px + 3, 0, pw - 1);
    let q0 = src[src_base + u32(py * pw + x0c)];
    let q1 = src[src_base + u32(py * pw + x1c)];
    let q2 = src[src_base + u32(py * pw + x2c)];
    let q3 = src[src_base + u32(py * pw + x3c)];
    let col0 = q0.rgb;
    let col1 = q1.rgb;
    let col2 = q2.rgb;
    let col3 = q3.rgb;
    let cl0 = luma(col0);
    let cl1 = luma(col1);
    let cl2 = luma(col2);
    let cl3 = luma(col3);
    // по 4 независимых накопителя на пиксель — тот же порядок суммирования, что был у
    // однопиксельного ядра (k%4 → s0..s3 → (s0+s1)+(s2+s3)), только на 4 пикселя сразу.
    var a0 = 0.0; var a1 = 0.0; var a2 = 0.0; var a3 = 0.0;
    var b0 = 0.0; var b1 = 0.0; var b2 = 0.0; var b3 = 0.0;
    var c0 = 0.0; var c1 = 0.0; var c2 = 0.0; var c3 = 0.0;
    var e0 = 0.0; var e1 = 0.0; var e2 = 0.0; var e3 = 0.0;
    var k = k0;
    if (d.z != 0u) {
        // внутренняя плитка: все смещения укладываются в поле с запасом 10 px.
        // Линейное смещение dy*pw+dx уже посчитано в четвёртой доле tap, поэтому
        // адрес соседа — одно сложение с базовым индексом, без умножения на pw.
        let base_i = py * pw + px;
        loop {
            if (k + 3 < k1) {
                let t0 = taps[taps_base + u32(k)];
                let t1 = taps[taps_base + u32(k + 1)];
                let t2 = taps[taps_base + u32(k + 2)];
                let t3 = taps[taps_base + u32(k + 3)];
                let s0 = u32(base_i + i32(t0.w));
                let s1 = u32(base_i + i32(t1.w));
                let s2 = u32(base_i + i32(t2.w));
                let s3 = u32(base_i + i32(t3.w));
                a0 = a0 + contrib(cl0, col0, src[src_base + s0].rgb, t0.z);
                b0 = b0 + contrib(cl0, col0, src[src_base + s1].rgb, t1.z);
                c0 = c0 + contrib(cl0, col0, src[src_base + s2].rgb, t2.z);
                e0 = e0 + contrib(cl0, col0, src[src_base + s3].rgb, t3.z);
                a1 = a1 + contrib(cl1, col1, src[src_base + s0 + 1u].rgb, t0.z);
                b1 = b1 + contrib(cl1, col1, src[src_base + s1 + 1u].rgb, t1.z);
                c1 = c1 + contrib(cl1, col1, src[src_base + s2 + 1u].rgb, t2.z);
                e1 = e1 + contrib(cl1, col1, src[src_base + s3 + 1u].rgb, t3.z);
                a2 = a2 + contrib(cl2, col2, src[src_base + s0 + 2u].rgb, t0.z);
                b2 = b2 + contrib(cl2, col2, src[src_base + s1 + 2u].rgb, t1.z);
                c2 = c2 + contrib(cl2, col2, src[src_base + s2 + 2u].rgb, t2.z);
                e2 = e2 + contrib(cl2, col2, src[src_base + s3 + 2u].rgb, t3.z);
                a3 = a3 + contrib(cl3, col3, src[src_base + s0 + 3u].rgb, t0.z);
                b3 = b3 + contrib(cl3, col3, src[src_base + s1 + 3u].rgb, t1.z);
                c3 = c3 + contrib(cl3, col3, src[src_base + s2 + 3u].rgb, t2.z);
                e3 = e3 + contrib(cl3, col3, src[src_base + s3 + 3u].rgb, t3.z);
                k = k + 4;
            } else if (k < k1) {
                let t0 = taps[taps_base + u32(k)];
                let s0 = u32(base_i + i32(t0.w));
                a0 = a0 + contrib(cl0, col0, src[src_base + s0].rgb, t0.z);
                a1 = a1 + contrib(cl1, col1, src[src_base + s0 + 1u].rgb, t0.z);
                a2 = a2 + contrib(cl2, col2, src[src_base + s0 + 2u].rgb, t0.z);
                a3 = a3 + contrib(cl3, col3, src[src_base + s0 + 3u].rgb, t0.z);
                k = k + 1;
            } else {
                break;
            }
        }
    } else {
        loop {
            if (k + 3 < k1) {
                let t0 = taps[taps_base + u32(k)];
                let t1 = taps[taps_base + u32(k + 1)];
                let t2 = taps[taps_base + u32(k + 2)];
                let t3 = taps[taps_base + u32(k + 3)];
                a0 = a0 + contrib_c(cl0, col0, px, py, i32(t0.x), i32(t0.y), pw, ph, src_base, t0.z);
                b0 = b0 + contrib_c(cl0, col0, px, py, i32(t1.x), i32(t1.y), pw, ph, src_base, t1.z);
                c0 = c0 + contrib_c(cl0, col0, px, py, i32(t2.x), i32(t2.y), pw, ph, src_base, t2.z);
                e0 = e0 + contrib_c(cl0, col0, px, py, i32(t3.x), i32(t3.y), pw, ph, src_base, t3.z);
                a1 = a1 + contrib_c(cl1, col1, px + 1, py, i32(t0.x), i32(t0.y), pw, ph, src_base, t0.z);
                b1 = b1 + contrib_c(cl1, col1, px + 1, py, i32(t1.x), i32(t1.y), pw, ph, src_base, t1.z);
                c1 = c1 + contrib_c(cl1, col1, px + 1, py, i32(t2.x), i32(t2.y), pw, ph, src_base, t2.z);
                e1 = e1 + contrib_c(cl1, col1, px + 1, py, i32(t3.x), i32(t3.y), pw, ph, src_base, t3.z);
                a2 = a2 + contrib_c(cl2, col2, px + 2, py, i32(t0.x), i32(t0.y), pw, ph, src_base, t0.z);
                b2 = b2 + contrib_c(cl2, col2, px + 2, py, i32(t1.x), i32(t1.y), pw, ph, src_base, t1.z);
                c2 = c2 + contrib_c(cl2, col2, px + 2, py, i32(t2.x), i32(t2.y), pw, ph, src_base, t2.z);
                e2 = e2 + contrib_c(cl2, col2, px + 2, py, i32(t3.x), i32(t3.y), pw, ph, src_base, t3.z);
                a3 = a3 + contrib_c(cl3, col3, px + 3, py, i32(t0.x), i32(t0.y), pw, ph, src_base, t0.z);
                b3 = b3 + contrib_c(cl3, col3, px + 3, py, i32(t1.x), i32(t1.y), pw, ph, src_base, t1.z);
                c3 = c3 + contrib_c(cl3, col3, px + 3, py, i32(t2.x), i32(t2.y), pw, ph, src_base, t2.z);
                e3 = e3 + contrib_c(cl3, col3, px + 3, py, i32(t3.x), i32(t3.y), pw, ph, src_base, t3.z);
                k = k + 4;
            } else if (k < k1) {
                let t0 = taps[taps_base + u32(k)];
                a0 = a0 + contrib_c(cl0, col0, px, py, i32(t0.x), i32(t0.y), pw, ph, src_base, t0.z);
                a1 = a1 + contrib_c(cl1, col1, px + 1, py, i32(t0.x), i32(t0.y), pw, ph, src_base, t0.z);
                a2 = a2 + contrib_c(cl2, col2, px + 2, py, i32(t0.x), i32(t0.y), pw, ph, src_base, t0.z);
                a3 = a3 + contrib_c(cl3, col3, px + 3, py, i32(t0.x), i32(t0.y), pw, ph, src_base, t0.z);
                k = k + 1;
            } else {
                break;
            }
        }
    }
    let acc0 = (a0 + b0) + (c0 + e0);
    let acc1 = (a1 + b1) + (c1 + e1);
    let acc2 = (a2 + b2) + (c2 + e2);
    let acc3 = (a3 + b3) + (c3 + e3);
    if (x0 < w) { out[store_base] = select(0.0, acc0, q0.a > 0.0); }
    if (x0 + 1 < w) { out[store_base + 1u] = select(0.0, acc1, q1.a > 0.0); }
    if (x0 + 2 < w) { out[store_base + 2u] = select(0.0, acc2, q2.a > 0.0); }
    if (x0 + 3 < w) { out[store_base + 3u] = select(0.0, acc3, q3.a > 0.0); }
}
"#;

const REDUCE_SHADER: &str = r#"
struct Head {
    gx: u32, gy: u32, chunks: u32, n: u32,
    slot0: u32, pad0: u32, pad1: u32, pad2: u32,
};
@group(0) @binding(0) var<storage, read> part: array<f32>;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;
@group(0) @binding(2) var<storage, read> params: array<vec4<u32>>;
@group(0) @binding(3) var<uniform> head: Head;

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let wi = id.x / 16u;
    let tx = id.x % 16u;
    let job = wi / head.gx;
    if (job >= head.n) { return; }
    let wx = wi - job * head.gx;
    let x = i32(wx * 16u + tx);
    let y = i32(id.y);
    let slot = head.slot0 + job;
    let b = params[slot * 16u + 1u];
    let c = params[slot * 16u + 2u];
    let d = params[slot * 16u + 3u];
    let w = i32(b.x);
    let h = i32(b.y);
    if (x >= w || y >= h) { return; }
    let chunks = i32(b.w);
    let part_base = d.x;
    let out_base = d.y;
    let oi = y * w + x;
    let stride = w * h;
    var acc = 0.0;
    for (var k = 0; k < chunks; k = k + 1) {
        acc = acc + part[part_base + u32(k * stride + oi)];
    }
    out[out_base + u32(oi)] = clamp(acc / bitcast<f32>(c.y), 0.0, 1.0);
}
"#;

/// Готовые смещения кольца по толщине: строятся на процессоре один раз.
struct Taps {
    bytes: Vec<u8>,
    count: u32,
    weight: f32,
}

/// Пакетные буферы: только растут, живут всё время работы устройства. Bind group'ы
/// создаются один раз вместе с буферами и переиспользуются всеми пачками.
struct Bufs {
    src: wgpu::Buffer,
    src_cap: u64,
    taps: wgpu::Buffer,
    taps_cap: u64,
    out: wgpu::Buffer,
    out_cap: u64,
    luma: wgpu::Buffer,
    luma_cap: u64,
    part: wgpu::Buffer,
    part_cap: u64,
    read: wgpu::Buffer,
    read_cap: u64,
    params: wgpu::Buffer,
    params_cap: u64,
    head: wgpu::Buffer,
    head_cap: u64,
    bg_field: wgpu::BindGroup,
    bg_chroma: wgpu::BindGroup,
    bg_details_luma: wgpu::BindGroup,
    bg_details: wgpu::BindGroup,
    bg_reduce: wgpu::BindGroup,
}

enum Kind {
    Field { pw: usize, ph: usize, ox: usize, oy: usize, w: usize, h: usize, thickness: f32 },
    Chroma { pw: usize, ph: usize, pad: usize, key: (i32, i32), canvas: (i32, i32), paper: [f32; 3], ca: paint_core::adjust::ChromaticAberration },
    Details { pw: usize, ph: usize, pad: usize, key: (i32, i32), canvas: (i32, i32), paper: [f32; 3] },
}

enum Out {
    Field(Vec<f32>),
    Chroma(Vec<[f32; 4]>),
    Details(Vec<[f32; 4]>),
    Fail,
}

/// Вход задания: либо собственный буфер (одиночный вызов), либо заимствованный на время
/// пакетного вызова (пачка `field_many` ждёт все задания до возврата, поэтому исходные
/// буферы вызывающего живы и не меняются — копировать 113 КБ на плитку не нужно).
enum SrcBuf {
    Owned(Vec<[f32; 4]>),
    OwnedLuma(Vec<f32>),
    Borrowed { ptr: *const u8, len_bytes: usize },
}

// SAFETY: заимствованный указатель используется только пока `field_many` не вернулся,
// а он не возвращается раньше, чем диспетчер закончил все задания пачки.
unsafe impl Send for SrcBuf {}
unsafe impl Sync for SrcBuf {}

impl SrcBuf {
    #[inline]
    fn bytes(&self) -> &[u8] {
        match self {
            SrcBuf::Owned(v) => unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 16) },
            SrcBuf::OwnedLuma(v) => unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 4) },
            SrcBuf::Borrowed { ptr, len_bytes } => unsafe { std::slice::from_raw_parts(*ptr, *len_bytes) },
        }
    }
    #[inline]
    fn len_bytes(&self) -> usize {
        self.bytes().len()
    }
}

/// Одно задание: вход либо уже скопирован, либо заимствован до конца пачки; результат
/// кладёт пакетный проход, забирает вызывающий поток.
struct Job {
    kind: Kind,
    src: SrcBuf,
    out: Mutex<Option<Out>>,
    ready: AtomicBool,
    cv: Condvar,
}

thread_local! {
    /// Возврат входных буферов: без него каждая плитка «линий» выделяла бы и отдавала
    /// системе 113–200 КБ.
    static POOL: std::cell::RefCell<Vec<Vec<[f32; 4]>>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_src(src: &[[f32; 4]]) -> Vec<[f32; 4]> {
    POOL.with(|p| {
        let mut pool = p.borrow_mut();
        let mut v = pool.pop().unwrap_or_default();
        v.clear();
        v.extend_from_slice(src);
        v
    })
}

fn give_src(v: Vec<[f32; 4]>) {
    POOL.with(|p| {
        let mut pool = p.borrow_mut();
        if pool.len() < 96 {
            pool.push(v);
        }
    });
}

/// Очередь заданий, общая для рабочих потоков и потока-диспетчера.
struct Q {
    mu: Mutex<Vec<Arc<Job>>>,
    cv: Condvar,
    has_jobs: AtomicBool,
    closed: AtomicBool,
}

struct GpuInner {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    pipeline: wgpu::ComputePipeline,
    chroma_pipeline: wgpu::ComputePipeline,
    details_luma_pipeline: wgpu::ComputePipeline,
    details_fast_pipeline: wgpu::ComputePipeline,
    details_pipeline: wgpu::ComputePipeline,
    reduce_pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    reduce_layout: wgpu::BindGroupLayout,
    taps: Mutex<Vec<(u64, Arc<Taps>)>>,
    bufs: Mutex<Option<Bufs>>,
    q: Arc<Q>,
    failed: Mutex<bool>,
}

pub struct Gpu {
    inner: Arc<GpuInner>,
}

const TILE: usize = paint_core::tile::TILE as usize;
/// Слот параметров задания: 256 байт (16 vec4).
const SLOT: u32 = 256;
const SLOT_V4: u32 = 16;

fn align256(v: u64) -> u64 {
    v.max(16).div_ceil(256) * 256
}

fn copy_f32(out: &mut [f32], data: &[u8]) {
    if cfg!(target_endian = "little") {
        // SAFETY: out и data не пересекаются, data ровно out.len()*4 байт (нарезка буфера).
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), out.as_mut_ptr() as *mut u8, out.len() * 4);
        }
    } else {
        for (o, px) in out.iter_mut().zip(data.as_chunks::<4>().0) {
            *o = f32::from_le_bytes(*px);
        }
    }
}

fn copy_px(out: &mut [[f32; 4]], data: &[u8]) {
    if cfg!(target_endian = "little") {
        // SAFETY: out и data не пересекаются, data ровно out.len()*16 байт.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), out.as_mut_ptr() as *mut u8, out.len() * 16);
        }
    } else {
        for (o, px) in out.iter_mut().zip(data.as_chunks::<16>().0) {
            for i in 0..4 {
                o[i] = f32::from_le_bytes([px[i * 4], px[i * 4 + 1], px[i * 4 + 2], px[i * 4 + 3]]);
            }
        }
    }
}

fn put_u32(dst: &mut [u8], at: usize, v: u32) {
    dst[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

impl GpuInner {
    fn is_failed(&self) -> bool {
        *self.failed.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn taps_for(&self, thickness: f32, pw: usize) -> Arc<Taps> {
        let key = ((thickness.to_bits() as u64) << 32) | pw as u64;
        let build = || {
            let (offsets, weight) = paint_core::adjust::line_art_taps(thickness);
            let mut bytes = Vec::with_capacity(offsets.len() * 16);
            for o in &offsets {
                // Четвёртая доля — линейное смещение соседа в плоском поле с запасом:
                // dy * pw + dx. Внутренние плитки (запас ≥ радиуса) складывают его с
                // базовым индексом и не тратят умножения на каждый tap.
                let lin = o[1] * pw as f32 + o[0];
                for v in [o[0], o[1], o[2], lin] {
                    bytes.extend_from_slice(&v.to_le_bytes());
                }
            }
            Arc::new(Taps { bytes, count: offsets.len() as u32, weight })
        };
        if let Ok(mut list) = self.taps.lock() {
            if let Some((_, t)) = list.iter().find(|(k, _)| *k == key) {
                return t.clone();
            }
            let t = build();
            list.push((key, t.clone()));
            if list.len() > 16 {
                list.remove(0);
            }
            return t;
        }
        build()
    }

    fn ualign(&self) -> u64 {
        256u64.max(self.device.limits().min_uniform_buffer_offset_alignment as u64)
    }

    /// Отдать задание и дождаться результата. Пачки считает выделенный поток-диспетчер
    /// (см. `dispatch_loop`), поэтому ожидание — только сам проход видеокарты.
    fn submit(&self, job: Arc<Job>) -> Out {
        if self.is_failed() {
            return Out::Fail;
        }
        {
            let mut q = self.q.mu.lock().unwrap_or_else(|e| e.into_inner());
            q.push(job.clone());
            self.q.has_jobs.store(true, Ordering::Release);
        }
        self.q.cv.notify_one();
        self.wait_job(&job)
    }

    fn wait_job(&self, job: &Job) -> Out {
        let t0 = std::time::Instant::now();
        loop {
            if job.ready.load(Ordering::Acquire) {
                return job.out.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or(Out::Fail);
            }
            if t0.elapsed().as_micros() >= 40 {
                break;
            }
            std::hint::spin_loop();
        }
        let mut g = job.out.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(o) = g.take() {
                return o;
            }
            if job.ready.load(Ordering::Acquire) {
                return Out::Fail;
            }
            let (ng, _) = job.cv.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner());
            g = ng;
        }
    }

    /// Отдать сразу много заданий: все они попадают в одну пачку диспетчера и считаются
    /// одним проходом видеокарты, затем ждём результаты всех.
    fn submit_many(&self, jobs: &[Arc<Job>]) -> Vec<Out> {
        if jobs.is_empty() {
            return Vec::new();
        }
        if self.is_failed() {
            return jobs.iter().map(|_| Out::Fail).collect();
        }
        {
            let mut q = self.q.mu.lock().unwrap_or_else(|e| e.into_inner());
            for job in jobs {
                q.push(job.clone());
            }
            self.q.has_jobs.store(true, Ordering::Release);
        }
        self.q.cv.notify_one();
        jobs.iter().map(|j| self.wait_job(j)).collect()
    }

    /// Поток-диспетчер: забирает из очереди всё, что накопилось, и считает одним проходом.
    /// Между пачками крутится на месте ~150 мкс (штрих шлёт волны каждые ~0.5 мс), потом
    /// засыпает на условной переменной до следующего задания.
    fn dispatch_loop(self: Arc<Self>) {
        let weak: Weak<GpuInner> = Arc::downgrade(&self);
        let q = self.q.clone();
        drop(self);
        loop {
            let mut got: Option<Vec<Arc<Job>>> = None;
            let spin_until = std::time::Instant::now() + std::time::Duration::from_micros(150);
            loop {
                if q.has_jobs.load(Ordering::Acquire) {
                    let mut g = q.mu.lock().unwrap_or_else(|e| e.into_inner());
                    if !g.is_empty() {
                        let batch: Vec<Arc<Job>> = g.drain(..).collect();
                        q.has_jobs.store(false, Ordering::Release);
                        got = Some(batch);
                    }
                }
                if got.is_some() || q.closed.load(Ordering::Acquire) || std::time::Instant::now() >= spin_until {
                    break;
                }
                std::hint::spin_loop();
            }
            let mut batch = match got {
                Some(b) => b,
                None => {
                    let mut g = q.mu.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if !g.is_empty() {
                            let batch: Vec<Arc<Job>> = g.drain(..).collect();
                            q.has_jobs.store(false, Ordering::Release);
                            break batch;
                        }
                        if q.closed.load(Ordering::Acquire) {
                            return;
                        }
                        g = q.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                }
            };
            // Сбор пачки: рабочие потоки (12 штриховых) кладут задания не строго в один миг,
            // поэтому после первого ждём «тишину» 40 мкс (не дольше 200 мкс всего) и
            // забираем всё, что успело прийти: один проход видеокарты вместо нескольких.
            {
                let t0 = std::time::Instant::now();
                let mut last = t0;
                loop {
                    if q.has_jobs.load(Ordering::Acquire) {
                        let mut g = q.mu.lock().unwrap_or_else(|e| e.into_inner());
                        if !g.is_empty() {
                            batch.extend(g.drain(..));
                            q.has_jobs.store(false, Ordering::Release);
                            last = std::time::Instant::now();
                        }
                    }
                    if q.closed.load(Ordering::Acquire) {
                        break;
                    }
                    let now = std::time::Instant::now();
                    if now.duration_since(last) >= std::time::Duration::from_micros(15)
                        || now.duration_since(t0) >= std::time::Duration::from_micros(80)
                    {
                        break;
                    }
                    std::hint::spin_loop();
                }
            };
            let Some(inner) = weak.upgrade() else { return };
            let results = if inner.is_failed() { None } else { inner.run_batch(&batch) };
            match results {
                Some(rs) => {
                    for (job, r) in batch.into_iter().zip(rs) {
                        *job.out.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
                        job.ready.store(true, Ordering::Release);
                        job.cv.notify_all();
                    }
                }
                None => {
                    if let Ok(mut f) = inner.failed.lock() {
                        *f = true;
                    }
                    for job in batch {
                        *job.out.lock().unwrap_or_else(|e| e.into_inner()) = Some(Out::Fail);
                        job.ready.store(true, Ordering::Release);
                        job.cv.notify_all();
                    }
                }
            }
        }
    }

    /// Один общий проход по видеокарте для всей пачки заданий. `None` — отказ устройства
    /// (тогда все задания пачки получат `Fail`, а вызывающие посчитают процессором).
    fn run_batch(&self, batch: &[Arc<Job>]) -> Option<Vec<Out>> {

        let n = batch.len();
        let mut results: Vec<Out> = (0..n).map(|_| Out::Fail).collect();
        let mut valid = vec![false; n];
        let mut src_off = vec![0u64; n];
        let mut out_off = vec![0u64; n];
        let mut luma_off = vec![0u64; n];
        let mut part_off = vec![0u64; n];
        let mut part_len = vec![0u64; n];
        let mut fin_len = vec![0u64; n];
        let mut read_off = vec![0u64; n];
        let mut chunks_v = vec![0u32; n];
        let mut per_v = vec![0u32; n];
        let mut tap_idx: Vec<usize> = vec![0; n];
        // (биты толщины, смещения кольца, смещение в общем буфере)
        let mut tap_list: Vec<(u64, Arc<Taps>, u64)> = Vec::new();
        let (mut src_total, mut out_total, mut luma_total, mut part_total, mut read_total, mut taps_total) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
        let details_fast = batch.iter().all(|job| match &job.kind {
            Kind::Details { pad, .. } => *pad <= 20,
            _ => true,
        }) && batch.iter().any(|job| matches!(job.kind, Kind::Details { .. }));
        for (i, job) in batch.iter().enumerate() {
            let sb = job.src.len_bytes() as u64;
            if sb == 0 {
                continue;
            }
            let mut plen = 0u64;
            let ok = match &job.kind {
                Kind::Field { pw, ph, ox, oy, w, h, thickness } => {
                    if *w == 0 || *h == 0 || *ox + *w > *pw || *oy + *h > *ph || *w > 255 || *h > 255 {
                        false
                    } else {
                        let key = ((thickness.to_bits() as u64) << 32) | *pw as u64;
                        let j = match tap_list.iter().position(|t| t.0 == key) {
                            Some(j) => j,
                            None => {
                                let t = self.taps_for(*thickness, *pw);
                                let at = taps_total;
                                taps_total += align256(t.bytes.len() as u64);
                                tap_list.push((key, t, at));
                                tap_list.len() - 1
                            }
                        };
                        tap_idx[i] = j;
                        let count = tap_list[j].1.count;
                        if count == 0 {
                            false
                        } else {
                            // 32 доли на пиксель: поток делает ~34 смещения вместо ~68 — меньше зависимая цепочка
// на поток (задержки загрузок прячутся большим числом потоков), а частичные суммы
// (32×16 КБ = 512 КБ на плитку) для видеокарты дёшевы.
                            let chunks = count.div_ceil({
                                static TAP_CHUNK: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| {
                                    std::env::var("PAINT_GPU_TAPS").ok().and_then(|v| v.parse().ok()).filter(|&v| (8..=440).contains(&v)).unwrap_or(32)
                                });
                                *TAP_CHUNK
                            }).clamp(1, 32);
                            let per = count.div_ceil(chunks).max(1);
                            let real_chunks = count.div_ceil(per);
                            chunks_v[i] = real_chunks;
                            per_v[i] = per;
                            plen = real_chunks as u64 * (*w * *h * 4) as u64;
                            true
                        }
                    }
                }
                Kind::Chroma { pw, ph, .. } => *pw > 0 && *ph > 0 && job.src.len_bytes() == pw * ph * 16,
                Kind::Details { pw, ph, .. } => *pw > 0 && *ph > 0 && job.src.len_bytes() == pw * ph * 4,
            };
            if !ok {
                continue;
            }
            valid[i] = true;
            src_off[i] = src_total;
            src_total += align256(sb);
            part_len[i] = plen;
            part_off[i] = part_total;
            part_total += align256(plen);
            out_off[i] = out_total;
            let fl = match &job.kind {
                Kind::Field { w, h, .. } => (*w * *h * 4) as u64,
                Kind::Chroma { .. } => (TILE * TILE * 16) as u64,
                Kind::Details { .. } => (TILE * TILE * 16) as u64,
            };
            fin_len[i] = fl;
            out_total += align256(fl);
            luma_off[i] = 0;
            read_off[i] = read_total;
            read_total += fl;
        }
        if src_total == 0 {
            return Some(results);
        }
        // Группы полевых заданий с одинаковой сеткой (w, h, chunks): одна группа — один
        // dispatch. Хроматические задания всегда одной сетки — одна группа.
        let mut groups: Vec<((usize, usize, u32), Vec<usize>)> = Vec::new();
        let mut chroma_jobs: Vec<usize> = Vec::new();
        let mut details_jobs: Vec<usize> = Vec::new();
        for i in 0..n {
            if !valid[i] {
                continue;
            }
            match &batch[i].kind {
                Kind::Field { w, h, .. } => {
                    let gk = (*w, *h, chunks_v[i]);
                    match groups.iter_mut().find(|g| g.0 == gk) {
                        Some(g) => g.1.push(i),
                        None => groups.push((gk, vec![i])),
                    }
                }
                Kind::Chroma { .. } => chroma_jobs.push(i),
                Kind::Details { .. } => details_jobs.push(i),
            }
        }
        let mut slot_of = vec![u32::MAX; n];
        let mut next_slot = 0u32;
        for (_, js) in &groups {
            for &i in js {
                slot_of[i] = next_slot;
                next_slot += 1;
            }
        }
        let chroma_slot0 = next_slot;
        for &i in &chroma_jobs {
            slot_of[i] = next_slot;
            next_slot += 1;
        }
        let details_slot0 = next_slot;
        for &i in &details_jobs {
            slot_of[i] = next_slot;
            next_slot += 1;
        }
        let n_slots = next_slot;
        let ualign = self.ualign();
        // У полевых групп две «головы»: поле (16×16 потоков по 4 пикселя = 64 столбца)
        // и reduce (16×16 потоков по 1 пикселю). Хроматика и «Детали» — по одной в конце.
        let n_heads = groups.len() * 2 + usize::from(!chroma_jobs.is_empty()) + usize::from(!details_jobs.is_empty());
        let head_len = n_heads as u64 * ualign;
        let params_len = n_slots as u64 * SLOT as u64;
        // Параметры заданий: слот 256 байт, 4 vec4 (поле) или 5 vec4 (хроматика).
        let mut params_bytes = vec![0u8; params_len as usize];
        for i in 0..n {
            if !valid[i] {
                continue;
            }
            let at = slot_of[i] as usize * SLOT as usize;
            match &batch[i].kind {
                Kind::Field { pw, ph, ox, oy, w, h, .. } => {
                    let t = &tap_list[tap_idx[i]].1;
                    // Внутренняя плитка: поля с запасом ≥10 px со всех сторон (радиус
                    // кольца ограничен 10) — смещения гарантированно внутри поля, шейдер
                    // идёт быстрым путём без ограничений координат.
                    let interior = (*ox >= 10 && *oy >= 10 && *ox + *w + 10 <= *pw && *oy + *h + 10 <= *ph) as u32;
                    let p: [u32; 16] = [
                        *pw as u32,
                        *ph as u32,
                        *ox as u32,
                        *oy as u32,
                        *w as u32,
                        *h as u32,
                        t.count,
                        chunks_v[i],
                        per_v[i],
                        t.weight.to_bits(),
                        (src_off[i] / 16) as u32,
                        (tap_list[tap_idx[i]].2 / 16) as u32,
                        (part_off[i] / 4) as u32,
                        (out_off[i] / 4) as u32,
                        interior,
                        0,
                    ];
                    for (k, v) in p.iter().enumerate() {
                        put_u32(&mut params_bytes, at + k * 4, *v);
                    }
                }
                Kind::Chroma { pw, ph, pad, key, canvas, paper, ca } => {
                    let bits = |v: f32| v.to_bits();
                    let p: [u32; 20] = [
                        *pw as u32,
                        *ph as u32,
                        *pad as u32,
                        0,
                        (key.0 * paint_core::tile::TILE) as u32,
                        (key.1 * paint_core::tile::TILE) as u32,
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
                        (src_off[i] / 16) as u32,
                        (out_off[i] / 16) as u32,
                        0,
                    ];
                    for (k, v) in p.iter().enumerate() {
                        put_u32(&mut params_bytes, at + k * 4, *v);
                    }
                }
                Kind::Details { pw, ph, pad, key, canvas, paper } => {
                    let bits = |v: f32| v.to_bits();
                    let (clarity_r, structure_r) = paint_core::adjust::details_radii(*canvas);
                    let p: [u32; 24] = [
                        *pw as u32,
                        *ph as u32,
                        *pad as u32,
                        0,
                        (key.0 * paint_core::tile::TILE) as u32,
                        (key.1 * paint_core::tile::TILE) as u32,
                        canvas.0.max(1) as u32,
                        canvas.1.max(1) as u32,
                        0,
                        0,
                        0,
                        0,
                        0,
                        bits(paper[0]),
                        bits(paper[1]),
                        bits(paper[2]),
                        // Плоскость яркости — array<f32>, а не vec4: смещение в элементах вчетверо больше.
                        (src_off[i] / 4) as u32,
                        (out_off[i] / 16) as u32,
                        clarity_r as u32,
                        structure_r as u32,
                        (luma_off[i] / 4) as u32,
                        0,
                        0,
                        0,
                    ];
                    for (k, v) in p.iter().enumerate() {
                        put_u32(&mut params_bytes, at + k * 4, *v);
                    }
                }
            }
        }
        let mut head_bytes = vec![0u8; head_len as usize];
        let mut put_head = |gi: usize, gx: u32, gy: u32, chunks: u32, nj: u32, slot0: u32| {
            let at = gi * ualign as usize;
            for (k, v) in [gx, gy, chunks, nj, slot0, 0, 0, 0].iter().enumerate() {
                put_u32(&mut head_bytes, at + k * 4, *v);
            }
        };
        for (gi, ((w, h, chunks), js)) in groups.iter().enumerate() {
            put_head(gi, (*w as u32).div_ceil(64), (*h as u32).div_ceil(16), *chunks, js.len() as u32, slot_of[js[0]]);
            put_head(groups.len() + gi, (*w as u32).div_ceil(16), (*h as u32).div_ceil(16), *chunks, js.len() as u32, slot_of[js[0]]);
        }
        if !chroma_jobs.is_empty() {
            put_head(groups.len() * 2, (TILE as u32).div_ceil(16), (TILE as u32).div_ceil(16), 1, chroma_jobs.len() as u32, chroma_slot0);
        }
        if !details_jobs.is_empty() {
            let base = groups.len() * 2 + usize::from(!chroma_jobs.is_empty());
            let gx = if details_fast { 4 } else { 8 };
            put_head(base, gx, 4, 1, details_jobs.len() as u32, details_slot0);
        }
        let mut slot = self.bufs.lock().unwrap_or_else(|e| e.into_inner());
        let fits = slot.as_ref().is_some_and(|b| {
            b.src_cap >= src_total
                && b.taps_cap >= taps_total
                && b.out_cap >= out_total
                && b.luma_cap >= luma_total
                && b.part_cap >= part_total
                && b.read_cap >= read_total
                && b.params_cap >= params_len
                && b.head_cap >= head_len
        });
        if !fits {
            let make = |size: u64, usage| self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("gpu_lineart_batch"), size: size.max(256), usage, mapped_at_creation: false });
            let sc = align256(src_total);
            let tc = align256(taps_total);
            let oc = align256(out_total);
            let lc = align256(luma_total);
            let pc = align256(part_total);
            let rc = align256(read_total);
            let uc = align256(params_len);
            let hc = align256(head_len);
            let src = make(sc, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
            let taps = make(tc, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
            let out = make(oc, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
            let luma = make(lc, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
            let part = make(pc, wgpu::BufferUsages::STORAGE);
            let read = make(rc, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);
            let params = make(uc, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
            let head = make(hc, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
            let nz = |v: u64| std::num::NonZeroU64::new(v.max(16));
            macro_rules! ent {
                ($binding:expr, $buffer:expr, $size:expr) => {
                    wgpu::BindGroupEntry {
                        binding: $binding,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: $buffer, offset: 0, size: nz($size) }),
                    }
                };
            }
            let bg_field = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_lineart_field"),
                layout: &self.layout,
                entries: &[ent!(0, &src, sc), ent!(1, &taps, tc), ent!(2, &part, pc), ent!(3, &params, uc), ent!(4, &head, 32)],
            });
            let bg_chroma = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_lineart_chroma"),
                layout: &self.layout,
                entries: &[ent!(0, &src, sc), ent!(1, &taps, tc), ent!(2, &out, oc), ent!(3, &params, uc), ent!(4, &head, 32)],
            });
            let bg_details_luma = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_details_luma"),
                layout: &self.layout,
                entries: &[ent!(0, &src, sc), ent!(1, &taps, tc), ent!(2, &luma, lc), ent!(3, &params, uc), ent!(4, &head, 32)],
            });
            let bg_details = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_details"),
                layout: &self.layout,
                entries: &[ent!(0, &src, sc), ent!(1, &luma, lc), ent!(2, &out, oc), ent!(3, &params, uc), ent!(4, &head, 32)],
            });
            let bg_reduce = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_lineart_reduce"),
                layout: &self.reduce_layout,
                entries: &[ent!(0, &part, pc), ent!(1, &out, oc), ent!(2, &params, uc), ent!(3, &head, 32)],
            });
            *slot = Some(Bufs {
                src,
                src_cap: sc,
                taps,
                taps_cap: tc,
                out,
                out_cap: oc,
                luma,
                luma_cap: lc,
                part,
                part_cap: pc,
                read,
                read_cap: rc,
                params,
                params_cap: uc,
                head,
                head_cap: hc,
                bg_field,
                bg_chroma,
                bg_details_luma,
                bg_details,
                bg_reduce,
            });
        }
        let b = slot.as_ref()?;
        let gt0 = std::time::Instant::now();

        // Входные данные — прямо в staging-память очереди, без промежуточной копии.
        let mut wrote = false;
        if let Some(mut view) = std::num::NonZeroU64::new(src_total).and_then(|sz| self.queue.write_buffer_with(&b.src, 0, sz)) {
            let dst: &mut [u8] = &mut view;
            for (i, job) in batch.iter().enumerate() {
                if !valid[i] {
                    continue;
                }
                let bytes = job.src.len_bytes();
                // SAFETY: простые данные без указателей; dst не меньше src_total.
                unsafe {
                    std::ptr::copy_nonoverlapping(job.src.bytes().as_ptr(), dst.as_mut_ptr().add(src_off[i] as usize), bytes);
                }
            }
            wrote = true;
        }
        if !wrote {
            let mut src_stage = vec![0u8; src_total as usize];
            for (i, job) in batch.iter().enumerate() {
                if !valid[i] {
                    continue;
                }
                let bytes = job.src.len_bytes();
                unsafe {
                    std::ptr::copy_nonoverlapping(job.src.bytes().as_ptr(), src_stage.as_mut_ptr().add(src_off[i] as usize), bytes);
                }
            }
            self.queue.write_buffer(&b.src, 0, &src_stage);
        }
        if taps_total > 0 {
            let mut taps_stage = vec![0u8; taps_total as usize];
            for (_, t, at) in &tap_list {
                taps_stage[*at as usize..*at as usize + t.bytes.len()].copy_from_slice(&t.bytes);
            }
            self.queue.write_buffer(&b.taps, 0, &taps_stage);
        }
        self.queue.write_buffer(&b.params, 0, &params_bytes);
        if head_len > 0 {
            self.queue.write_buffer(&b.head, 0, &head_bytes);
        }
        let gt1 = std::time::Instant::now();
        // Проверку шейдера и нехватку памяти достаточно сделать один раз: каждый
        // `pop_error_scope` — ещё один синхронный опрос устройства.
        static CHECKED: AtomicBool = AtomicBool::new(false);
        let check = !CHECKED.swap(true, Ordering::Relaxed);
        if check {
            self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        }

        let mut enc = self.device.create_command_encoder(&Default::default());
        if !groups.is_empty() {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            for (gi, ((w, h, chunks), js)) in groups.iter().enumerate() {
                let gx = (*w as u32).div_ceil(64);
                let gy = (*h as u32).div_ceil(16);
                pass.set_bind_group(0, &b.bg_field, &[(gi as u64 * ualign) as u32]);
                pass.dispatch_workgroups(gx * js.len() as u32, gy, *chunks);
            }
        }
        if !chroma_jobs.is_empty() {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.chroma_pipeline);
            let hi = groups.len() * 2;
            pass.set_bind_group(0, &b.bg_chroma, &[(hi as u64 * ualign) as u32]);
            let g4 = (TILE as u32).div_ceil(16);
            pass.dispatch_workgroups(g4 * chroma_jobs.len() as u32, g4, 1);
        }
        if !details_jobs.is_empty() {
            let base = groups.len() * 2 + usize::from(!chroma_jobs.is_empty());
            let first = details_jobs[0];
            let (pw, ph) = match &batch[first].kind {
                Kind::Details { pw, ph, .. } => (*pw, *ph),
                _ => (TILE as usize, TILE as usize),
            };
            let mut pass = enc.begin_compute_pass(&Default::default());
                if details_fast {
                    pass.set_pipeline(&self.details_fast_pipeline);
                } else {
                    pass.set_pipeline(&self.details_pipeline);
                }
                pass.set_bind_group(0, &b.bg_chroma, &[(base as u64 * ualign) as u32]);
                if details_fast {
                    // 4 блока по X × 4 блока по Y = вся плитка 64×64, вход — плоскость яркости.
                    pass.dispatch_workgroups(4 * details_jobs.len() as u32, 4, 1);
                } else {
                    let g4 = (TILE as u32).div_ceil(8);
                    pass.dispatch_workgroups(g4 * details_jobs.len() as u32, g4, 1);
                }
        }
        if !groups.is_empty() {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.reduce_pipeline);
            for (gi, ((w, h, _), js)) in groups.iter().enumerate() {
                let gx = (*w as u32).div_ceil(16);
                let gy = (*h as u32).div_ceil(16);
                pass.set_bind_group(0, &b.bg_reduce, &[((groups.len() + gi) as u64 * ualign) as u32]);
                pass.dispatch_workgroups(gx * js.len() as u32, gy, 1);
            }
        }
        for i in 0..n {
            if valid[i] {
                enc.copy_buffer_to_buffer(&b.out, out_off[i], &b.read, read_off[i], fin_len[i]);
            }
        }

        let gt2 = std::time::Instant::now();
        let sub = self.queue.submit(Some(enc.finish()));
        let slice = b.read.slice(..read_total);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
        let mapped = rx.recv().unwrap_or(false);
        let gt3 = std::time::Instant::now();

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

        for (i, job) in batch.iter().enumerate() {
            if !valid[i] {
                continue;
            }
            let at = read_off[i] as usize;
            results[i] = match &job.kind {
                Kind::Field { w, h, .. } => {
                    let cnt = *w * *h;
                    let mut out = vec![0.0f32; cnt];
                    copy_f32(&mut out, &data[at..at + cnt * 4]);
                    Out::Field(out)
                }
                Kind::Chroma { .. } => {
                    let cnt = TILE * TILE;
                    let mut out = vec![[0.0f32; 4]; cnt];
                    copy_px(&mut out, &data[at..at + cnt * 16]);
                    Out::Chroma(out)
                }
                Kind::Details { .. } => {
                    let cnt = TILE * TILE;
                    let mut out = vec![[0.0f32; 4]; cnt];
                    copy_px(&mut out, &data[at..at + cnt * 16]);
                    Out::Details(out)
                }
            };
        }
        drop(data);
        b.read.unmap();
        if std::env::var_os("PAINT_GPU_TIME").is_some() {
            let gt4 = std::time::Instant::now();
            eprintln!(
                "gpurb n={n} src={:.2}MB up={:.2}ms enc={:.2}ms wait={:.2}ms copy={:.2}ms",
                src_total as f64 / 1e6,
                (gt1 - gt0).as_secs_f64() * 1000.0,
                (gt2 - gt1).as_secs_f64() * 1000.0,
                (gt3 - gt2).as_secs_f64() * 1000.0,
                (gt4 - gt3).as_secs_f64() * 1000.0
            );
        }
        Some(results)
    }
}

impl Gpu {
    pub fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>) -> Option<Self> {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("gpu_lineart"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let chroma_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_chroma"),
            source: wgpu::ShaderSource::Wgsl(CHROMA_SHADER.into()),
        });
        let details_fast_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_details_fast"),
            source: wgpu::ShaderSource::Wgsl(DETAILS_FAST_SHADER.into()),
        });
        let details_luma_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_details_luma"),
            source: wgpu::ShaderSource::Wgsl(DETAILS_LUMA_SHADER.into()),
        });
        let details_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_details"),
            source: wgpu::ShaderSource::Wgsl(DETAILS_SHADER.into()),
        });
        let reduce_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_lineart_reduce"),
            source: wgpu::ShaderSource::Wgsl(REDUCE_SHADER.into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None };
        let storage = |read_only| wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None };
        let head_u = || wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: std::num::NonZeroU64::new(32),
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_lineart"),
            entries: &[
                entry(0, storage(true)),
                entry(1, storage(true)),
                entry(2, storage(false)),
                entry(3, storage(true)),
                entry(4, head_u()),
            ],
        });
        let reduce_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_lineart_reduce"),
            entries: &[entry(0, storage(true)), entry(1, storage(false)), entry(2, storage(true)), entry(3, head_u())],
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
        let details_fast_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_details_fast"),
            layout: Some(&pl),
            module: &details_fast_module,
            entry_point: "main",
            compilation_options: Default::default(),
            cache: None,
        });
        let details_luma_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_details_luma"),
            layout: Some(&pl),
            module: &details_luma_module,
            entry_point: "main",
            compilation_options: Default::default(),
            cache: None,
        });
        let details_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_details"),
            layout: Some(&pl),
            module: &details_module,
            entry_point: "main",
            compilation_options: Default::default(),
            cache: None,
        });
        let rpl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("gpu_lineart_reduce"), bind_group_layouts: &[&reduce_layout], push_constant_ranges: &[] });
        let reduce_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_lineart_reduce"),
            layout: Some(&rpl),
            module: &reduce_module,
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
        let inner = Arc::new(GpuInner {
            device,
            queue,
            pipeline,
            chroma_pipeline,
            details_luma_pipeline,
            details_fast_pipeline,
            details_pipeline,
            reduce_pipeline,
            layout,
            reduce_layout,
            taps: Mutex::new(Vec::new()),
            bufs: Mutex::new(None),
            q: Arc::new(Q { mu: Mutex::new(Vec::new()), cv: Condvar::new(), has_jobs: AtomicBool::new(false), closed: AtomicBool::new(false) }),
            failed: Mutex::new(false),
        });
        let disp = inner.clone();
        let _ = std::thread::Builder::new().name("gpu-lineart-dispatch".into()).spawn(move || disp.dispatch_loop());
        Some(Gpu { inner })
    }

    fn submit_job(&self, kind: Kind, src: &[[f32; 4]]) -> Out {
        if self.inner.is_failed() {
            return Out::Fail;
        }
        let job = Arc::new(Job {
            kind,
            src: SrcBuf::Owned(take_src(src)),
            out: Mutex::new(None),
            ready: AtomicBool::new(false),
            cv: Condvar::new(),
        });
        let r = self.inner.submit(job.clone());
        if let Ok(j) = Arc::try_unwrap(job) {
            if let SrcBuf::Owned(v) = j.src {
                give_src(v);
            }
        }
        r
    }
}

impl Drop for GpuInner {
    fn drop(&mut self) {
        self.q.closed.store(true, Ordering::Release);
        self.q.cv.notify_all();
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
        let r = self.submit_job(Kind::Chroma { pw, ph, pad, key, canvas, paper, ca: *ca }, padded);
        match r {
            Out::Chroma(v) => Some(v),
            _ => None,
        }
    }

    fn details_field(
        &self,
        luma_plane: &[f32],
        pw: usize,
        ph: usize,
        pad: usize,
        key: (i32, i32),
        canvas: (i32, i32),
    ) -> Option<Vec<[f32; 4]>> {
        if self.inner.is_failed() {
            return None;
        }
        let job = Arc::new(Job {
            kind: Kind::Details { pw, ph, pad, key, canvas, paper: [0.0; 3] },
            src: SrcBuf::OwnedLuma(luma_plane.to_vec()),
            out: Mutex::new(None),
            ready: AtomicBool::new(false),
            cv: Condvar::new(),
        });
        let r = self.inner.submit(job);
        match r {
            Out::Details(v) => Some(v),
            _ => None,
        }
    }

    fn details_field_many(&self, qs: &[paint_core::document::DetailsQuery<'_>]) -> Vec<Option<Vec<[f32; 4]>>> {
        if qs.is_empty() {
            return Vec::new();
        }
        if self.inner.is_failed() {
            return vec![None; qs.len()];
        }
        let jobs: Vec<Arc<Job>> = qs
            .iter()
            .map(|q| {
                Arc::new(Job {
                    kind: Kind::Details { pw: q.pw, ph: q.ph, pad: q.pad, key: q.key, canvas: q.canvas, paper: q.paper },
                    src: SrcBuf::Borrowed { ptr: q.padded.as_ptr() as *const u8, len_bytes: q.padded.len() * 4 },
                    out: Mutex::new(None),
                    ready: AtomicBool::new(false),
                    cv: Condvar::new(),
                })
            })
            .collect();
        let outs = self.inner.submit_many(&jobs);
        outs.into_iter()
            .map(|out| match out {
                Out::Details(v) => Some(v),
                _ => None,
            })
            .collect()
    }

    fn chromatic_many(&self, qs: &[paint_core::document::ChromaQuery<'_>]) -> Vec<Option<Vec<[f32; 4]>>> {
        if qs.is_empty() {
            return Vec::new();
        }
        if self.inner.is_failed() {
            return vec![None; qs.len()];
        }
        let jobs: Vec<Arc<Job>> = qs
            .iter()
            .map(|q| {
                Arc::new(Job {
                    kind: Kind::Chroma { pw: q.pw, ph: q.ph, pad: q.pad, key: q.key, canvas: q.canvas, paper: q.paper, ca: q.ca },
                    // заимствуем на время вызова: submit_many ждёт все задания до возврата
                    src: SrcBuf::Borrowed { ptr: q.padded.as_ptr() as *const u8, len_bytes: q.padded.len() * 16 },
                    out: Mutex::new(None),
                    ready: AtomicBool::new(false),
                    cv: Condvar::new(),
                })
            })
            .collect();
        let outs = self.inner.submit_many(&jobs);
        outs.into_iter()
            .map(|out| match out {
                Out::Chroma(v) => Some(v),
                _ => None,
            })
            .collect()
    }

    fn field(&self, padded: &[[f32; 4]], pw: usize, ph: usize, ox: usize, oy: usize, w: usize, h: usize, thickness: f32) -> Option<Vec<f32>> {
        let r = self.submit_job(Kind::Field { pw, ph, ox, oy, w, h, thickness }, padded);
        match r {
            Out::Field(v) => Some(v),
            _ => None,
        }
    }

    fn field_many(&self, qs: &[paint_core::document::FieldQuery<'_>]) -> Vec<Option<Vec<f32>>> {
        if qs.is_empty() {
            return Vec::new();
        }
        if self.inner.is_failed() {
            return vec![None; qs.len()];
        }
        let jobs: Vec<Arc<Job>> = qs
            .iter()
            .map(|q| {
                Arc::new(Job {
                    kind: Kind::Field { pw: q.pw, ph: q.ph, ox: q.ox, oy: q.oy, w: q.w, h: q.h, thickness: q.thickness },
                    // заимствуем на время вызова: submit_many ждёт все задания до возврата
                    src: SrcBuf::Borrowed { ptr: q.padded.as_ptr() as *const u8, len_bytes: q.padded.len() * 16 },
                    out: Mutex::new(None),
                    ready: AtomicBool::new(false),
                    cv: Condvar::new(),
                })
            })
            .collect();
        let outs = self.inner.submit_many(&jobs);
        let mut res = Vec::with_capacity(jobs.len());
        for (_job, out) in jobs.into_iter().zip(outs) {
            res.push(match out {
                Out::Field(v) => Some(v),
                _ => None,
            });
        }
        res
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
            let (mut worst, mut wi) = (0.0f32, 0usize);
            for (i, (a, b)) in gpu.iter().zip(&cpu).enumerate() {
                let d = (a - b).abs();
                if d > worst {
                    worst = d;
                    wi = i;
                }
            }
            eprintln!("толщина {thickness}: худшая разница {worst} в ({}, {}) gpu={} cpu={}", wi % 64, wi / 64, gpu[wi], cpu[wi]);

            assert!(worst < 0.002, "толщина {thickness}: разница {worst}");
        }
    }

    /// Пачка полей (`field_many`) должна давать бит в бит те же поля, что одиночные вызовы.
    #[test]
    fn field_many_matches_single() {
        let Some(g) = device() else { return };
        let n = 84usize;
        let px = padded(n);
        let ths = [3.0f32, 13.0, 24.0, 7.5];
        let qs: Vec<paint_core::document::FieldQuery<'_>> = ths
            .iter()
            .map(|&t| paint_core::document::FieldQuery { padded: &px, pw: n, ph: n, ox: 10, oy: 10, w: 64, h: 64, thickness: t })
            .collect();
        let many = g.field_many(&qs);
        assert_eq!(many.len(), qs.len());
        for (k, q) in qs.iter().enumerate() {
            let one = g.field(q.padded, q.pw, q.ph, q.ox, q.oy, q.w, q.h, q.thickness).expect("одиночное поле");
            let m = many[k].as_ref().expect("поле из пачки");
            assert_eq!(one.len(), m.len());
            assert!(one.iter().zip(m).all(|(a, b)| a.to_bits() == b.to_bits()), "поле {k} из пачки отличается");
        }
        // Замер: 48 плиток одной пачкой (как кадр большого штриха при уменьшении).
        let px48: Vec<Vec<[f32; 4]>> = (0..48).map(|i| padded_with_seed(n, i)).collect();
        let q48: Vec<paint_core::document::FieldQuery<'_>> = px48
            .iter()
            .map(|p| paint_core::document::FieldQuery { padded: p, pw: n, ph: n, ox: 10, oy: 10, w: 64, h: 64, thickness: 13.0 })
            .collect();
        let _ = g.field_many(&q48); // прогрев
        for cnt in [1usize, 4, 12, 24, 48] {
            let t = std::time::Instant::now();
            let r = g.field_many(&q48[..cnt]);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            assert!(r.iter().all(|x| x.is_some()));
            eprintln!("field_many {cnt}: {ms:.2} ms ({:.3} ms/плитка)", ms / cnt as f64);
        }
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let r = g.field_many(&q48);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            assert!(r.iter().all(|x| x.is_some()));
            eprintln!("field_many 48: {ms:.2} ms ({:.3} ms/плитка)", ms / 48.0);
        }
        // Тонкое кольцо (почти нет выборок): сколько стоит сама пачка на плитку.
        let q_thin: Vec<paint_core::document::FieldQuery<'_>> = px48
            .iter()
            .map(|p| paint_core::document::FieldQuery { padded: p, pw: n, ph: n, ox: 10, oy: 10, w: 64, h: 64, thickness: 0.5 })
            .collect();
        let _ = g.field_many(&q_thin);
        for _ in 0..2 {
            let t = std::time::Instant::now();
            let r = g.field_many(&q_thin);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            assert!(r.iter().all(|x| x.is_some()));
            eprintln!("field_many thin 48: {ms:.2} ms ({:.3} ms/плитка)", ms / 48.0);
        }
        let taps13 = paint_core::adjust::line_art_taps(13.0).0.len();
        let taps05 = paint_core::adjust::line_art_taps(0.5).0.len();
        eprintln!("taps: 13 -> {taps13}, 0.5 -> {taps05}");
    }

    fn padded_with_seed(n: usize, seed: usize) -> Vec<[f32; 4]> {
        let mut px = vec![[0.0f32; 4]; n * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x * (7 + seed % 5) + y * 13 + seed * 31) % 200) as f32 / 255.0;
                let a = if (x / 9 + y / 11 + seed) % 5 == 0 { 0.0 } else { 1.0 };
                px[y * n + x] = [v * a, (1.0 - v) * a, v * 0.5 * a, a];
            }
        }
        px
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
        paint_core::chromatic_apply(&mut cpu, &px, n, 10, (0, 0), (64, 64), [1.0, 1.0, 1.0], &ca);
        let worst = gpu.iter().zip(&cpu).flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| (x - y).abs())).fold(0.0f32, f32::max);
        eprintln!("色差: худшая разница {worst}");
        assert!(worst < 0.02, "色差: разница {worst}");
    }

    /// Замер: `cargo test --release -p paint-gpu-lineart chromatic_speed -- --ignored --nocapture`.
    #[test]
    #[ignore = "замер"]
    fn chromatic_speed() {
        use paint_core::adjust::ChromaticAberration;
        let Some(g) = device() else { return };
        let ca = ChromaticAberration { strength: 98.0, edge_sharpen: 34.0, angle: 0.0, corner_boost: 32.0, dynamic_blur: 62.0, ..Default::default() };
        let pad = ca.reach().max(1) as usize;
        let n = 64 + pad * 2;
        let px = padded(n);
        for pass in 0..6 {
            let t = std::time::Instant::now();
            std::hint::black_box(g.chromatic(&px, n, n, pad, (0, 0), (64, 64), [1.0, 1.0, 1.0], &ca).expect("считается"));
            eprintln!("色差, проход {pass}: {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        let mut out = vec![[1.0f32; 4]; 64 * 64];
        paint_core::chromatic_apply(&mut out, &px, n, pad, (0, 0), (64, 64), [1.0, 1.0, 1.0], &ca);
        eprintln!("процессор: {:?}", t.elapsed());
    }

    /// Видеокарта считает то же поле «Деталей», что процессор, для быстрого (pad<=20) и
    /// общего (pad>20) путей; после общего `details_combine_tile` картинка совпадает с CPU.
    #[test]
    fn details_matches_cpu() {
        use paint_core::adjust::Details;
        let Some(g) = device() else { return };
        let cases = [
            Details { sharpness: 73.0, clarity: -41.0, dehaze: 26.0, structure: 88.0, center: -57.0, emboss: 55.0 },
            Details { sharpness: 100.0, clarity: 100.0, dehaze: 100.0, structure: 100.0, center: 100.0, emboss: 100.0 },
            Details { sharpness: -100.0, clarity: 15.0, dehaze: -30.0, structure: -60.0, center: 40.0, emboss: -85.0 },
        ];
        for canvas in [(3000, 2000), (6400, 6400)] {
            let pad = paint_core::adjust::details_field_margin(canvas) as usize;
            let n = 64 + pad * 2;
            let px = padded(n);
            for key in [(0, 0), (23, 15)] {
                let paper = [1.0, 1.0, 1.0];
                let cpu_field = paint_core::details_build_field(&px, n, pad, key, canvas, paper);
                let luma = paint_core::details_build_luma(&px, n, pad, key, canvas, paper);
                let gpu_field = g.details_field(&luma, n, n, pad, key, canvas).expect("считается");
                let cpu_from_luma = paint_core::details_field_from_luma(&luma, n, pad, canvas);
                let lw = cpu_field.iter().zip(&cpu_from_luma).flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| (x - y).abs())).fold(0.0f32, f32::max);
                assert!(lw == 0.0, "яркостная плоскость расходится: {lw}");
                let fworst = gpu_field.iter().zip(&cpu_field).flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| (x - y).abs())).fold(0.0f32, f32::max);
                eprintln!("поле деталей canvas={canvas:?} pad={pad} key={key:?}: худшая разница {fworst}");
                assert!(fworst < 1e-6, "поле деталей {canvas:?}: разница {fworst}");
                for (k, d) in cases.iter().enumerate() {
                    let mut base_tile = vec![[0.0f32; 4]; 64 * 64];
                    for ty in 0..64usize {
                        let row = (ty + pad) * n + pad;
                        base_tile[ty * 64..(ty + 1) * 64].copy_from_slice(&px[row..row + 64]);
                    }
                    let mut gpu = vec![[0.0f32; 4]; 64 * 64];
                    paint_core::details_combine_tile(&mut gpu, &base_tile, &gpu_field, key, canvas, d);
                    let mut cpu = vec![[0.0f32; 4]; 64 * 64];
                    paint_core::details_apply(&mut cpu, &px, n, pad, key, canvas, [1.0, 1.0, 1.0], d);
                    let worst = gpu.iter().zip(&cpu).flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| (x - y).abs())).fold(0.0f32, f32::max);
                    eprintln!("детали canvas={canvas:?} {k} key={key:?}: худшая разница {worst}");
                    assert!(worst < 1e-6, "детали {canvas:?} {k}: разница {worst}");
                }
            }
        }
        // Пачка из нескольких заданий: смещения исходников в общем буфере должны считаться
        // в элементах f32, иначе каждая плитка после первой читает чужую плоскость яркости.
        for canvas in [(3000, 2000), (6400, 6400)] {
            let pad = paint_core::adjust::details_field_margin(canvas) as usize;
            let n = 64 + pad * 2;
            let lumas: Vec<Vec<f32>> = (0..4)
                .map(|i| {
                    let key = ((i % 2) as i32, (i / 2) as i32);
                    paint_core::details_build_luma(&padded_with_seed(n, i), n, pad, key, canvas, [1.0, 1.0, 1.0])
                })
                .collect();
            let qs: Vec<paint_core::document::DetailsQuery<'_>> = lumas
                .iter()
                .enumerate()
                .map(|(i, l)| paint_core::document::DetailsQuery {
                    padded: l,
                    pw: n,
                    ph: n,
                    pad,
                    key: ((i % 2) as i32, (i / 2) as i32),
                    canvas,
                    paper: [1.0, 1.0, 1.0],
                })
                .collect();
            let batch = g.details_field_many(&qs);
            for (i, q) in qs.iter().enumerate() {
                let got = batch[i].as_ref().expect("поле пачки");
                let want = paint_core::details_field_from_luma(q.padded, n, pad, canvas);
                let worst = got
                    .iter()
                    .zip(&want)
                    .flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| (x - y).abs()))
                    .fold(0.0f32, f32::max);
                assert!(worst < 1e-6, "пачка деталей canvas={canvas:?} задание {i}: разница {worst}");
            }
        }
    }

    /// Замер пачки полей «Детали» (1/4/16/64 плитки).
    #[test]
    #[ignore = "замер"]
    fn details_batch_speed() {
        let Some(g) = device() else { return };
        for (label, canvas) in [("fast", (3000, 2000)), ("generic", (6400, 6400))] {
            let pad = paint_core::adjust::details_field_margin(canvas) as usize;
            let n = 64 + pad * 2;
            let lumas: Vec<Vec<f32>> = (0..64)
                .map(|i| {
                    let key = ((i % 8) as i32, (i / 8) as i32);
                    let p = padded_with_seed(n, i);
                    paint_core::details_build_luma(&p, n, pad, key, canvas, [1.0, 1.0, 1.0])
                })
                .collect();
            let qs: Vec<paint_core::document::DetailsQuery<'_>> = lumas
                .iter()
                .enumerate()
                .map(|(i, l)| paint_core::document::DetailsQuery {
                    padded: l, pw: n, ph: n, pad, key: ((i % 8) as i32, (i / 8) as i32), canvas, paper: [1.0, 1.0, 1.0],
                })
                .collect();
            let _ = g.details_field_many(&qs[..1]);
            for cnt in [1usize, 4, 16, 64] {
                let t = std::time::Instant::now();
                let r = g.details_field_many(&qs[..cnt]);
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                assert!(r.iter().all(|x| x.is_some()));
                eprintln!("details_field_many[{label} pad={pad}] {cnt}: {ms:.2} ms ({:.3} ms/плитка)", ms / cnt as f64);
            }
        }
    }

    /// Замер: `cargo test --release -p paint-gpu-lineart details_speed -- --ignored --nocapture`.
    #[test]
    #[ignore = "замер"]
    fn details_speed() {
        let Some(g) = device() else { return };
        let canvas = (3000, 2000);
        let pad = paint_core::adjust::details_field_margin(canvas) as usize;
        let n = 64 + pad * 2;
        let px = padded(n);
        let luma = paint_core::details_build_luma(&px, n, pad, (0, 0), canvas, [1.0, 1.0, 1.0]);
        for pass in 0..6 {
            let t = std::time::Instant::now();
            std::hint::black_box(g.details_field(&luma, n, n, pad, (0, 0), canvas).expect("считается"));
            eprintln!("поле деталей, проход {pass}: {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        std::hint::black_box(paint_core::details_build_field(&px, n, pad, (0, 0), canvas, [1.0, 1.0, 1.0]));
        eprintln!("поле деталей процессор: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        std::hint::black_box(paint_core::details_field_from_luma(&luma, n, pad, canvas));
        eprintln!("поле деталей процессор (по плоскости яркости): {:?}", t.elapsed());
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

    /// Замер пропускной способности поля «линий» на видеокарте (одиночно и пачкой).
    #[test]
    #[ignore]
    fn field_speed_probe() {
        let Some(g) = device() else { return };
        let n = 84usize;
        let px = padded(n);
        let thickness = 13.0f32;
        for _ in 0..3 {
            let _ = g.field(&px, n, n, 10, 10, 64, 64, thickness);
        }
        let reps = 20;
        let t = std::time::Instant::now();
        for _ in 0..reps {
            let _ = g.field(&px, n, n, 10, 10, 64, 64, thickness);
        }
        let single = t.elapsed().as_secs_f64() * 1000.0 / reps as f64;
        let t = std::time::Instant::now();
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(|| {
                    for _ in 0..4 {
                        let _ = g.field(&px, n, n, 10, 10, 64, 64, thickness);
                    }
                });
            }
        });
        let all = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!("field: одиночно {single:.3} ms/шт; 12 потоков × 4 = 48 шт за {all:.2} ms → {:.3} ms/шт", all / 48.0);
        // Волна «все разом»: 12 потоков за барьером, затем каждый шлёт 1 задание (одна пачка
        // из 12) — чистое время одной волны для приложения.
        let bar = std::sync::Barrier::new(13);
        let times = std::sync::Mutex::new(Vec::<f64>::new());
        let tt = std::time::Instant::now();
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(|| {
                    bar.wait();
                    for _ in 0..4 {
                        let t1 = std::time::Instant::now();
                        let _ = g.field(&px, n, n, 10, 10, 64, 64, thickness);
                        times.lock().unwrap().push(t1.elapsed().as_secs_f64() * 1000.0);
                    }
                });
            }
            bar.wait();
            let _ = &tt;
        });
        let wave = tt.elapsed().as_secs_f64() * 1000.0;
        let mut tv = times.into_inner().unwrap();
        tv.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let sum: f64 = tv.iter().sum();
        eprintln!("field sync waves (12×4): {wave:.2} ms → {:.3} ms/шт; calls sum={sum:.2} min={:.3} med={:.3} max={:.3}", wave / 48.0, tv[0], tv[tv.len() / 2], tv[tv.len() - 1]);
        let ca = paint_core::adjust::ChromaticAberration { strength: 98.0, edge_sharpen: 34.0, angle: 0.0, corner_boost: 32.0, dynamic_blur: 62.0, ..Default::default() };
        for _ in 0..2 {
            let _ = g.chromatic(&px, n, n, 10, (0, 0), (64, 64), [1.0, 1.0, 1.0], &ca);
        }
        let t = std::time::Instant::now();
        for _ in 0..reps {
            let _ = g.chromatic(&px, n, n, 10, (0, 0), (64, 64), [1.0, 1.0, 1.0], &ca);
        }
        let single_c = t.elapsed().as_secs_f64() * 1000.0 / reps as f64;
        let t = std::time::Instant::now();
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(|| {
                    for _ in 0..4 {
                        let _ = g.chromatic(&px, n, n, 10, (0, 0), (64, 64), [1.0, 1.0, 1.0], &ca);
                    }
                });
            }
        });
        let all_c = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!("chroma: одиночно {single_c:.3} ms/шт; 12 потоков × 4 = 48 шт за {all_c:.2} ms → {:.3} ms/шт", all_c / 48.0);
    }

    /// Полный путь показа на видеокарте: пачка 64 плиток и одна плитка после прогрева.
    #[test]
    fn details_batch_cache_matches_fresh() {
        use paint_core::adjust::{Adjust, Details};
        let Some(g) = device() else { return };
        paint_core::document::set_line_art_field_gpu(Some(Arc::new(g)));
        let adj = |d: Details| {
            let mut l = paint_core::Layer::new("adj");
            l.adjust = Some(Adjust::Details(d));
            l
        };
        let d1 = Details::default();
        let d2 = Details { clarity: 45.0, structure: 35.0, ..d1 };
        let keys: Vec<(i32, i32)> = (0..8).flat_map(|y| (0..8).map(move |x| (x, y))).collect();
        let mut doc = painted(512, 512, 2);
        doc.layers.push(adj(d1));
        let dr = doc.display_render();
        let _ = doc.render_tiles_with(&keys, &dr);
        doc.layers.last_mut().unwrap().adjust = Some(Adjust::Details(d2));
        let dr2 = doc.display_render();
        let got = doc.render_tiles_with(&keys, &dr2);
        let mut fresh = painted(512, 512, 2);
        fresh.layers.push(adj(d2));
        let drf = fresh.display_render();
        let want = fresh.render_tiles_with(&keys, &drf);
        let mut worst = 0i32;
        let mut bad = 0;
        for (k, a, b) in keys.iter().zip(&got).zip(&want).map(|((k, a), b)| (k, a, b)) {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                let d = (*x as i32 - *y as i32).abs();
                if d > worst {
                    worst = d;
                    if d > 4 && bad < 5 {
                        bad += 1;
                        eprintln!("bad tile {k:?} byte {i}: {x} vs {y} (delta {d})");
                    }
                }
            }
        }
        paint_core::document::set_line_art_field_gpu(None);
        assert!(worst <= 2, "Details batch vs fresh: max diff {worst}");
    }

    #[test]
    #[ignore = "замер"]
    fn app_details_speed() {
        use paint_core::adjust::{Adjust, ChromaticAberration, Details};
        let Some(g) = device() else { return };
        paint_core::document::set_line_art_field_gpu(Some(Arc::new(g)));
        let adj = |a: Adjust| {
            let mut l = paint_core::Layer::new("adj");
            l.adjust = Some(a);
            l
        };
        let keys: Vec<(i32, i32)> = (0..8).flat_map(|y| (0..8).map(move |x| (x, y))).collect();
        for (label, a) in [
            ("Chromatic", Adjust::ChromaticAberration(ChromaticAberration::default())),
            ("Details", Adjust::Details(Details::default())),
        ] {
            let mut doc = painted(2048, 2048, 4);
            doc.layers.push(adj(a.clone()));
            let dr = doc.display_render();
            for pass in 0..3 {
                let t = std::time::Instant::now();
                let out = doc.render_tiles_with(&keys, &dr);
                eprintln!("{label} app batch64 pass{pass}: {:.2} ms ({} tiles)", t.elapsed().as_secs_f64() * 1000.0, out.len());
            }
            if let Some(l) = doc.layers.last_mut() {
                l.adjust = Some(match &l.adjust {
                    Some(Adjust::Details(d)) => Adjust::Details(Details { clarity: 45.0, structure: 35.0, ..*d }),
                    other => other.clone().unwrap(),
                });
            }
            let drp = doc.display_render();
            for pass in 0..2 {
                let t = std::time::Instant::now();
                let out = doc.render_tiles_with(&keys, &drp);
                eprintln!("{label} app batch64 slider{pass}: {:.2} ms ({} tiles)", t.elapsed().as_secs_f64() * 1000.0, out.len());
            }
            // Новый документ — холодная плитка.
            let mut doc2 = painted(2048, 2048, 4);
            doc2.layers.push(adj(a));
            let dr2 = doc2.display_render();
            let t = std::time::Instant::now();
            let _ = doc2.render_tile_with((3, 2), &dr2);
            let first = t.elapsed().as_secs_f64() * 1000.0;
            let mut worst = 0.0f64;
            for k in [(4, 2), (5, 3), (6, 4), (7, 5)] {
                let t = std::time::Instant::now();
                let _ = doc2.render_tile_with(k, &dr2);
                worst = worst.max(t.elapsed().as_secs_f64() * 1000.0);
            }
            eprintln!("{label} app single: {first:.2} ms, worst next {worst:.2} ms");
        }
        paint_core::document::set_line_art_field_gpu(None);
    }
}
