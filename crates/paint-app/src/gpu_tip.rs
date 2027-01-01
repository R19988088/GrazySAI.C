//! Отпечатки-картинки (笔尖) на видеокарте: покрытие обычного штриха и краска смешивающей
//! кисти. Формулы повторяют `paint-core::stroke` (`paint_tile`, `for_rows`, `lay`) один в один;
//! процессор остаётся запасным путём и эталоном для проверки.
//!
//! Вызов синхронный: штрих ждёт готовые плитки, иначе кадр показал бы старое покрытие. На
//! плитках 64×64 и пачке отпечатков это миллисекунды, а не десятки, как у поштучного счёта
//! картинки на CPU.

use eframe::wgpu;
use paint_core::pixel::Px;
use paint_core::selection::Selection;
use paint_core::tile::{Key, Tile, TILE_LEN};
use paint_core::tip_gpu::{HardDab, LayJob, MaskJob, TipDab, TipGpu, VramJob, VramWet};
use paint_core::Stamp;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

const MASK_SHADER: &str = r#"
struct Dab {
    a: vec4<f32>, // x, y, r, cos (аналитика: x, y, inner, группа)
    b: vec4<f32>, // sin, ratio, opacity, density (аналитика: edge, outer, opacity, convex)
    c: vec4<u32>, // x0, y0, x1, y1
    d: vec4<u32>, // layer, width, height, cap (аналитика: профиль-смещение, длина, флаги, cap)
    e: vec4<f32>, // зерно C3: плотность, сила яркости, сила маски плотности, kind (0 — картинка)
    f: vec4<f32>, // f.x — сила текстуры этого отпечатка в 1/256
    g: vec4<f32>, // своя краска отпечатка: rgb «premul» + плотность (w < 0 — общая краска пачки)
};
struct Job {
    j: vec4<u32>,   // tx, ty, первый отпечаток, сколько
    g: vec4<u32>,   // g.x — слой выпеченного зерна C3; g.z — потолок; g.w — жёсткая маска
    f: vec4<u32>,   // f.xyz — слои плиток «пятна»/«шума»/текстуры
    gb: vec4<f32>,  // коэффициенты порога «пятна» [a, b, c]
    gn: vec4<f32>,  // коэффициенты порога «шума» [a, b, c]
    gt: vec4<f32>,  // gt.x — сила текстуры (1/256)
    gf: vec4<u32>,  // gf.x — флаги полей (1..15 — режимы, 16/32/64 — наличие полей)
};
struct HardDab { a: vec4<f32>, b: vec4<f32>, c: vec4<u32>, d: vec4<u32> }; // x,y,inner,edge; a; rect; group

@group(0) @binding(0) var<storage, read> dabs: array<Dab>;
@group(0) @binding(1) var<storage, read> jobs: array<Job>;
// Покрытие плиток по два пикселя в слове; следом за ними (со слов `arrayLength(&jobs) * 2048`)
// лежат слова-флаги попаданий: так маска укладывается в лимит 8 storage-буферов шейдера.
@group(0) @binding(2) var<storage, read_write> cov: array<atomic<u32>>;
@group(0) @binding(4) var stamps: texture_2d_array<u32>;
@group(0) @binding(5) var stamp_sampler: sampler;
@group(0) @binding(7) var<storage, read> hard_dabs: array<HardDab>;
@group(0) @binding(8) var<storage, read_write> hard_tiles: array<u32>;
@group(0) @binding(9) var<storage, read> profiles: array<f32>;
@group(0) @binding(10) var<storage, read> field_buf: array<u32>;

fn tex_at(layer: i32, sw: i32, sh: i32, x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= sw || y >= sh) { return 0.0; }
    return f32(textureLoad(stamps, vec2<i32>(x, y), layer, 0).r);
}

fn sample_stamp(layer: i32, sw: i32, sh: i32, u: f32, v: f32) -> f32 {
    if (sw <= 0 || sh <= 0 || u < -0.5 || v < -0.5 || u >= f32(sw) + 0.5 || v >= f32(sh) + 0.5) { return 0.0; }
    let x = u - 0.5;
    let y = v - 0.5;
    let xf = floor(x);
    let yf = floor(y);
    let x0 = i32(xf);
    let y0 = i32(yf);
    let fx = x - xf;
    let fy = y - yf;
    let top = tex_at(layer, sw, sh, x0, y0) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0) * fx;
    let bottom = tex_at(layer, sw, sh, x0, y0 + 1) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0 + 1) * fx;
    return (top * (1.0 - fy) + bottom * fy) / 255.0;
}

fn profile_at(i: u32) -> f32 {
    let w = max(textureDimensions(stamps, 0).x, 1u);
    return bitcast<f32>(textureLoad(stamps, vec2<i32>(i32(i % w), i32(i / w)), 0, 0).r);
}
fn analytic_coverage(d: Dab, gx: i32, gy: i32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let dist = sqrt(cx * cx + cy * cy);
    let kind = u32(d.e.w);
    if (kind == 1u) {
        let len = i32(d.d.y);
        let u = max(min(dist, d.b.y) - d.a.z, 0.0);
        let t = u * (f32(len - 1) + 0.001) / d.b.x;
        let idx = clamp(i32(t), 0, len - 1);
        return profile_at(d.d.x + u32(idx));
    }
    if (kind == 2u) {
        let f = max(1.0 - max(dist - d.a.z, 0.0) / d.b.x, 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    if (kind == 3u) {
        let f = max(1.0 - dist * (1.0 / d.b.x), 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    return select(0.0, 1.0, dist <= d.b.y);
}

fn field_byte(layer: u32, lx: i32, ly: i32) -> u32 {
    if (layer == 0xffffffffu) { return 0u; }
    let idx = u32(ly * 64 + lx);
    let w = field_buf[layer * 1024u + (idx >> 2u)];
    return (w >> ((idx & 3u) * 8u)) & 255u;
}

// Поля «пятна»/«шума»/текстуры и «锐化» — та же последовательность, что в `DabGrain::apply`.
fn grain_fields_apply(cov_in: f32, gx: i32, gy: i32, job: Job, tex_strength: f32, is_stamp: bool, cx: f32, cy: f32, r: f32) -> f32 {
    let flags = job.gf.x;
    let lx = gx & 63;
    let ly = gy & 63;
    var cov = cov_in;
    let has_blot = (flags & 16u) != 0u;
    let has_noise = (flags & 32u) != 0u;
    let has_tex = (flags & 64u) != 0u;
    let flip = (flags & 1u) != 0u;
    let flip_alpha = (flags & 2u) != 0u;
    let sharpen = (flags & 4u) != 0u;
    let tex_flip = (flags & 8u) != 0u;
    if (has_blot || has_noise) {
        if (is_stamp && r > 0.0) {
            let q = min(sqrt(cx * cx + cy * cy) / r, 1.0);
            cov = cov * max(1.0 - 0.55 * q * q, 0.0);
        }
    }
    if (has_blot) {
        let g = f32(field_byte(job.f.x, lx, ly));
        let gf = select(g, 255.0 - g, flip);
        if (flip_alpha) {
            cov = clamp(cov * job.gb.y - gf * job.gb.x - job.gb.z, 0.0, 1.0);
        } else {
            cov = cov * clamp(1.0 - gf * job.gb.x / job.gb.y, 0.0, 1.0);
        }
    }
    if (has_noise) {
        let g = f32(field_byte(job.f.y, lx, ly));
        let gf = select(g, 255.0 - g, flip);
        if (flip_alpha) {
            cov = clamp(cov * job.gn.y - gf * job.gn.x - job.gn.z, 0.0, 1.0);
        } else {
            cov = cov * clamp(1.0 - gf * job.gn.x / job.gn.y, 0.0, 1.0);
        }
    }
    if (sharpen) {
        cov = clamp((cov - 0.5) * 2.0 + 0.5, 0.0, 1.0);
    }
    if (has_tex) {
        let g = f32(field_byte(job.f.z, lx, ly));
        let gf = select(g, 255.0 - g, tex_flip);
        let gi = u32(gf);
        let v = 16384u - ((((gi * 257u) >> 1u) + 1u) >> 1u);
        let sub = min((v * u32(tex_strength)) >> 8u, 65535u);
        let q = max(u32(cov * 16384.0), sub) - sub;
        cov = f32(q) * (1.0 / 16384.0);
    }
    return cov;
}

fn coverage(d: Dab, job: Job, gx: i32, gy: i32, gl: u32, mask_c: f32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    var c: f32;
    let is_stamp = d.e.w == 0.0;
    if (!is_stamp) {
        c = analytic_coverage(d, gx, gy);
        // Жёсткая маска штриха у аналитической формы стоит ДО зерна (как на CPU).
        if ((d.d.z & 1u) != 0u) {
            c = min(c, mask_c);
        }
    } else {
        let r = max(d.a.z, 0.01);
        let k = f32(max(d.d.y, d.d.z)) / (2.0 * r);
        let u = (cx * d.a.w + cy * d.b.x) * k + f32(d.d.y) / 2.0;
        let v = (-cx * d.b.x + cy * d.a.w) * k / max(d.b.y, 0.01) + f32(d.d.z) / 2.0;
        c = sample_stamp(i32(d.d.x), i32(d.d.y), i32(d.d.z), u, v);
    }
    var out_c = grain_apply(c, gl, gx & 63, gy & 63, d.e);
    if ((job.gf.x & 116u) != 0u) {
        out_c = grain_fields_apply(out_c, gx, gy, job, d.f.x, is_stamp, cx, cy, d.a.z);
    }
    return out_c;
}

struct PxRes { old: u32, flags: u32, hm: u32 }; // flags: бит 0 — покрытие изменилось, бит 1 — жёсткая маска изменилась

fn mask_px(job: Job, gx: i32, gy: i32, old_in: u32, hm_in: u32, hard_on: bool) -> PxRes {
    let gl = job.g.x;
    var hm = hm_in;
    var hard_any = false;
    var pi = 0u;
    let hcount = select(0u, arrayLength(&hard_dabs), hard_on);
    var old = old_in;
    var any = false;
    for (var n = 0u; n < job.j.w; n = n + 1u) {
        let d = dabs[job.j.z + n];
        if (d.e.w != 0.0) {
            let g = u32(d.a.w);
            while (pi < hcount && hard_dabs[pi].d.x <= g) {
                let hd = hard_dabs[pi];
                pi = pi + 1u;
                if (gx < bitcast<i32>(hd.c.x) || gx > bitcast<i32>(hd.c.z) || gy < bitcast<i32>(hd.c.y) || gy > bitcast<i32>(hd.c.w)) {
                    continue;
                }
                let cx = f32(gx) + 0.5 - hd.a.x;
                let cy = f32(gy) + 0.5 - hd.a.y;
                let dist = sqrt(cx * cx + cy * cy);
                let e = max(dist - hd.a.z, 0.0);
                let f = max(1.0 - e / max(hd.a.w, 1e-20), 0.0);
                let v = i32(((f * f * f - f) * hd.b.x + f) * 16384.0);
                if (v > 0 && u32(v) > hm) {
                    hm = u32(v);
                    hard_any = true;
                }
            }
        }
        if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) {
            continue;
        }
        if (old >= d.d.w) { continue; }
        let c = coverage(d, job, gx, gy, gl, f32(hm) * (1.0 / 16384.0));
        if (d.e.w != 0.0) {
            if (c <= 0.0) { continue; }
            let a = u32(c * d.b.z * 32768.0 + 0.5);
            if (a == 0u) { continue; }
            let inc = ((32768u - old) * a + 16384u) / 32768u;
            let sum = min(old + inc, d.d.w);
            if (sum > old) {
                old = sum;
                any = true;
            }
        } else {
            if (c <= 0.0) { continue; }
            let a = u32(c * d.b.z * 32768.0 + 0.5);
            let sum = old + ((32768u - old) * a + 16384u) / 32768u;
            old = min(sum, d.d.w);
            any = true;
        }
    }
    if (job.j.w == 0u) {
        while (pi < hcount) {
            let hd = hard_dabs[pi];
            pi = pi + 1u;
            if (gx < bitcast<i32>(hd.c.x) || gx > bitcast<i32>(hd.c.z) || gy < bitcast<i32>(hd.c.y) || gy > bitcast<i32>(hd.c.w)) {
                continue;
            }
            let cx = f32(gx) + 0.5 - hd.a.x;
            let cy = f32(gy) + 0.5 - hd.a.y;
            let dist = sqrt(cx * cx + cy * cy);
            let e = max(dist - hd.a.z, 0.0);
            let f = max(1.0 - e / max(hd.a.w, 1e-20), 0.0);
            let v = i32(((f * f * f - f) * hd.b.x + f) * 16384.0);
            if (v > 0 && u32(v) > hm) {
                hm = u32(v);
                hard_any = true;
            }
        }
    }
    var flags = 0u;
    if (any) { flags = flags | 1u; }
    if (hard_any) { flags = flags | 2u; }
    return PxRes(old, flags, hm);
}

// Покрытие и жёсткая маска лежат упакованными по два пикселя в одном u32 (младшие 16 бит —
// чётный пиксель строки, старшие — нечётный). Один вызов потока обрабатывает пару соседних
// пикселей: так канал вдвое короче, а запись в слово не требует атомарных.
@compute @workgroup_size(8, 8)
fn mask_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let tx = bitcast<i32>(job.j.x);
    let ty = bitcast<i32>(job.j.y);
    let hard_on = job.g.w != 0u;
    let row = wg.z * 8u + lid.y;
    let wcol = wg.y * 8u + lid.x;
    let gx = tx * 64 + i32(wcol * 2u);
    let gy = ty * 64 + i32(row);
    let widx = wg.x * 2048u + row * 32u + wcol;
    let hit_base = arrayLength(&jobs) * 2048u;
    let word = atomicLoad(&cov[widx]);
    var hword = 0u;
    if (hard_on) { hword = hard_tiles[widx]; }
    let a = mask_px(job, gx, gy, word & 65535u, hword & 65535u, hard_on);
    let b = mask_px(job, gx + 1, gy, word >> 16u, hword >> 16u, hard_on);
    let flags = a.flags | b.flags;
    if ((flags & 1u) != 0u) {
        atomicStore(&cov[widx], (a.old & 65535u) | ((b.old & 65535u) << 16u));
        atomicOr(&cov[hit_base + wg.x], 1u);
    }
    if ((flags & 2u) != 0u) {
        atomicOr(&cov[hit_base + wg.x], 2u);
    }
    if (hard_on) {
        let nh = (a.hm & 65535u) | ((b.hm & 65535u) << 16u);
        if (nh != hword) { hard_tiles[widx] = nh; }
    }
    if (job.j.w > 0u && (a.old < job.g.z || b.old < job.g.z)) {
        atomicOr(&cov[hit_base + wg.x], 4u);
    }
}
"#;

const COV_SHADER: &str = r#"
struct Dab {
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<u32>,
    d: vec4<u32>,
    e: vec4<f32>,
    f: vec4<f32>, // f.x — сила текстуры 1/256
    g: vec4<f32>, // своя краска отпечатка: rgb «premul» + плотность (w < 0 — общая краска пачки)
};
struct Job {
    j: vec4<u32>,   // tx, ty, first, count
    g: vec4<u32>,   // x — слой C3; y — слот; z — режим; w — fresh
    f: vec4<u32>,   // слои полей «пятна»/шума/текстуры
    gb: vec4<f32>,
    gn: vec4<f32>,
    gt: vec4<f32>,
    gf: vec4<u32>,
};
struct HardDab { a: vec4<f32>, b: vec4<f32>, c: vec4<u32>, d: vec4<u32> };

@group(0) @binding(0) var<storage, read> dabs: array<Dab>;
@group(0) @binding(1) var<storage, read> jobs: array<Job>;
@group(0) @binding(2) var<storage, read_write> cov: array<u32>;
@group(0) @binding(3) var<storage, read_write> hits: array<atomic<u32>>;
@group(0) @binding(4) var stamps: texture_2d_array<u32>;
@group(0) @binding(5) var stamp_sampler: sampler;
@group(0) @binding(7) var<storage, read> hard_dabs: array<HardDab>;
@group(0) @binding(8) var<storage, read> field_buf: array<u32>;

fn tex_at(layer: i32, sw: i32, sh: i32, x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= sw || y >= sh) { return 0.0; }
    return f32(textureLoad(stamps, vec2<i32>(x, y), layer, 0).r);
}

fn sample_stamp(layer: i32, sw: i32, sh: i32, u: f32, v: f32) -> f32 {
    if (sw <= 0 || sh <= 0 || u < -0.5 || v < -0.5 || u >= f32(sw) + 0.5 || v >= f32(sh) + 0.5) { return 0.0; }
    let x = u - 0.5;
    let y = v - 0.5;
    let xf = floor(x);
    let yf = floor(y);
    let x0 = i32(xf);
    let y0 = i32(yf);
    let fx = x - xf;
    let fy = y - yf;
    let top = tex_at(layer, sw, sh, x0, y0) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0) * fx;
    let bottom = tex_at(layer, sw, sh, x0, y0 + 1) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0 + 1) * fx;
    return (top * (1.0 - fy) + bottom * fy) / 255.0;
}

fn profile_at(i: u32) -> f32 {
    let w = max(textureDimensions(stamps, 0).x, 1u);
    return bitcast<f32>(textureLoad(stamps, vec2<i32>(i32(i % w), i32(i / w)), 0, 0).r);
}
fn analytic_coverage(d: Dab, gx: i32, gy: i32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let dist = sqrt(cx * cx + cy * cy);
    let kind = u32(d.e.w);
    if (kind == 1u) {
        let len = i32(d.d.y);
        let u = max(min(dist, d.b.y) - d.a.z, 0.0);
        let t = u * (f32(len - 1) + 0.001) / d.b.x;
        let idx = clamp(i32(t), 0, len - 1);
        return profile_at(d.d.x + u32(idx));
    }
    if (kind == 2u) {
        let f = max(1.0 - max(dist - d.a.z, 0.0) / d.b.x, 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    if (kind == 3u) {
        let f = max(1.0 - dist * (1.0 / d.b.x), 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    return select(0.0, 1.0, dist <= d.b.y);
}

fn field_byte(layer: u32, lx: i32, ly: i32) -> u32 {
    if (layer == 0xffffffffu) { return 0u; }
    let idx = u32(ly * 64 + lx);
    let w = field_buf[layer * 1024u + (idx >> 2u)];
    return (w >> ((idx & 3u) * 8u)) & 255u;
}

fn grain_fields_apply(cov_in: f32, gx: i32, gy: i32, job: Job, tex_strength: f32, is_stamp: bool, cx: f32, cy: f32, r: f32) -> f32 {
    let flags = job.gf.x;
    let lx = gx & 63;
    let ly = gy & 63;
    var cov = cov_in;
    let has_blot = (flags & 16u) != 0u;
    let has_noise = (flags & 32u) != 0u;
    let has_tex = (flags & 64u) != 0u;
    let flip = (flags & 1u) != 0u;
    let flip_alpha = (flags & 2u) != 0u;
    let sharpen = (flags & 4u) != 0u;
    let tex_flip = (flags & 8u) != 0u;
    if (has_blot || has_noise) {
        if (is_stamp && r > 0.0) {
            let q = min(sqrt(cx * cx + cy * cy) / r, 1.0);
            cov = cov * max(1.0 - 0.55 * q * q, 0.0);
        }
    }
    if (has_blot) {
        let g = f32(field_byte(job.f.x, lx, ly));
        let gf = select(g, 255.0 - g, flip);
        if (flip_alpha) {
            cov = clamp(cov * job.gb.y - gf * job.gb.x - job.gb.z, 0.0, 1.0);
        } else {
            cov = cov * clamp(1.0 - gf * job.gb.x / job.gb.y, 0.0, 1.0);
        }
    }
    if (has_noise) {
        let g = f32(field_byte(job.f.y, lx, ly));
        let gf = select(g, 255.0 - g, flip);
        if (flip_alpha) {
            cov = clamp(cov * job.gn.y - gf * job.gn.x - job.gn.z, 0.0, 1.0);
        } else {
            cov = cov * clamp(1.0 - gf * job.gn.x / job.gn.y, 0.0, 1.0);
        }
    }
    if (sharpen) {
        cov = clamp((cov - 0.5) * 2.0 + 0.5, 0.0, 1.0);
    }
    if (has_tex) {
        let g = f32(field_byte(job.f.z, lx, ly));
        let gf = select(g, 255.0 - g, tex_flip);
        let gi = u32(gf);
        let v = 16384u - ((((gi * 257u) >> 1u) + 1u) >> 1u);
        let sub = min((v * u32(tex_strength)) >> 8u, 65535u);
        let q = max(u32(cov * 16384.0), sub) - sub;
        cov = f32(q) * (1.0 / 16384.0);
    }
    return cov;
}

fn coverage_full(d: Dab, job: Job, gx: i32, gy: i32, gl: u32, mask_c: f32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    var c: f32;
    let is_stamp = d.e.w == 0.0;
    if (!is_stamp) {
        c = analytic_coverage(d, gx, gy);
        if ((d.d.z & 1u) != 0u) {
            c = min(c, mask_c);
        }
    } else {
        let r = max(d.a.z, 0.01);
        let k = f32(max(d.d.y, d.d.z)) / (2.0 * r);
        let u = (cx * d.a.w + cy * d.b.x) * k + f32(d.d.y) / 2.0;
        let v = (-cx * d.b.x + cy * d.a.w) * k / max(d.b.y, 0.01) + f32(d.d.z) / 2.0;
        c = sample_stamp(i32(d.d.x), i32(d.d.y), i32(d.d.z), u, v);
    }
    var out_c = grain_apply(c, gl, gx & 63, gy & 63, d.e);
    if ((job.gf.x & 116u) != 0u) {
        out_c = grain_fields_apply(out_c, gx, gy, job, d.f.x, is_stamp, cx, cy, d.a.z);
    }
    return out_c;
}

fn coverage_legacy(d: Dab, gx: i32, gy: i32, gl: u32) -> f32 {
    if (d.e.w > 0.0) { return analytic_coverage(d, gx, gy); }
    let r = max(d.a.z, 0.01);
    let k = f32(max(d.d.y, d.d.z)) / (2.0 * r);
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let u = (cx * d.a.w + cy * d.b.x) * k + f32(d.d.y) / 2.0;
    let v = (-cx * d.b.x + cy * d.a.w) * k / max(d.b.y, 0.01) + f32(d.d.z) / 2.0;
    let c = sample_stamp(i32(d.d.x), i32(d.d.y), i32(d.d.z), u, v);
    return grain_apply(c, gl, gx & 63, gy & 63, d.e);
}

@compute @workgroup_size(8, 8)
fn cov_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let tx = bitcast<i32>(job.j.x);
    let ty = bitcast<i32>(job.j.y);
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let gx = tx * 64 + lx;
    let gy = ty * 64 + ly;
    let slot = job.g.y;
    let mode = job.g.z;
    let fresh = job.g.w != 0u;
    let gl = job.g.x;
    let idx = slot * 4096u + u32(ly * 64 + lx);
    let old_word = select(cov[idx], 0u, fresh);
    var old = old_word & 65535u;
    var hm = select(old_word >> 16u, 0u, fresh);
    let hm0 = hm;
    var pi = 0u;
    let hcount = arrayLength(&hard_dabs);
    var any = false;
    for (var n = 0u; n < job.j.w; n = n + 1u) {
        let d = dabs[job.j.z + n];
        if (mode == 2u && d.e.w != 0.0) {
            let g = u32(d.a.w);
            while (pi < hcount && hard_dabs[pi].d.x <= g) {
                let hd = hard_dabs[pi];
                pi = pi + 1u;
                if (gx < bitcast<i32>(hd.c.x) || gx > bitcast<i32>(hd.c.z) || gy < bitcast<i32>(hd.c.y) || gy > bitcast<i32>(hd.c.w)) {
                    continue;
                }
                let cx = f32(gx) + 0.5 - hd.a.x;
                let cy = f32(gy) + 0.5 - hd.a.y;
                let dist = sqrt(cx * cx + cy * cy);
                let e = max(dist - hd.a.z, 0.0);
                let f = max(1.0 - e / max(hd.a.w, 1e-20), 0.0);
                let v = i32(((f * f * f - f) * hd.b.x + f) * 16384.0);
                if (v > 0 && u32(v) > hm) { hm = u32(v); }
            }
        }
        if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) {
            continue;
        }
        if (old >= d.d.w) { continue; }
        var c: f32;
        if (mode == 2u) {
            c = coverage_full(d, job, gx, gy, gl, f32(hm) * (1.0 / 16384.0));
        } else {
            c = coverage_legacy(d, gx, gy, gl);
        }
        if (c <= 0.0) { continue; }
        var nv = old;
        if (mode == 0u) {
            let a = u32(c * 32768.0 + 0.5);
            if (a == 0u) { continue; }
            let grow = ((d.d.w - old) * a + 16384u) / 32768u;
            nv = min(old + grow, d.d.w);
        } else {
            let a = u32(c * d.b.z * 32768.0 + 0.5);
            if (a == 0u) { continue; }
            let sum = old + ((32768u - old) * a + 16384u) / 32768u;
            nv = min(sum, d.d.w);
        }
        if (nv > old) {
            old = nv;
            any = true;
        }
    }
    if (mode == 2u && job.j.w == 0u) {
        while (pi < hcount) {
            let hd = hard_dabs[pi];
            pi = pi + 1u;
            if (gx < bitcast<i32>(hd.c.x) || gx > bitcast<i32>(hd.c.z) || gy < bitcast<i32>(hd.c.y) || gy > bitcast<i32>(hd.c.w)) {
                continue;
            }
            let cx = f32(gx) + 0.5 - hd.a.x;
            let cy = f32(gy) + 0.5 - hd.a.y;
            let dist = sqrt(cx * cx + cy * cy);
            let e = max(dist - hd.a.z, 0.0);
            let f = max(1.0 - e / max(hd.a.w, 1e-20), 0.0);
            let v = i32(((f * f * f - f) * hd.b.x + f) * 16384.0);
            if (v > 0 && u32(v) > hm) { hm = u32(v); }
        }
    }
    if (any || fresh || hm != hm0) {
        cov[idx] = (old & 65535u) | ((hm & 65535u) << 16u);
        atomicMax(&hits[wg.x], 1u);
    }
}
"#;

const LAY_SHADER: &str = r#"
struct Dab {
    a: vec4<f32>, // x, y, r, cos
    b: vec4<f32>, // sin, ratio, opacity, density
    c: vec4<u32>, // x0, y0, x1, y1
    d: vec4<u32>, // layer, width, height, cap
    e: vec4<f32>, // зерно C3: плотность, сила яркости, сила маски плотности, 0
    f: vec4<f32>, // f.x — сила текстуры 1/256
    g: vec4<f32>, // своя краска отпечатка: rgb «premul» + плотность (w < 0 — общая краска пачки)
};
struct Job { j: vec4<u32>, k: vec4<u32> }; // j: tx, ty, первый отпечаток, сколько; k.x: слот, k.w: слой выпеченного зерна
struct Params { paint: vec4<f32>, flags: vec4<u32>, po: vec4<f32>, pf: vec4<u32> };

@group(0) @binding(0) var<storage, read> dabs: array<Dab>;
@group(0) @binding(1) var<storage, read> jobs: array<Job>;
@group(0) @binding(2) var<storage, read_write> pixels: array<u32>;
@group(0) @binding(3) var<storage, read_write> cov: array<u32>;
@group(0) @binding(4) var<storage, read_write> hits: array<atomic<u32>>;
@group(0) @binding(5) var stamps: texture_2d_array<u32>;
@group(0) @binding(6) var<uniform> par: Params;
@group(0) @binding(7) var<storage, read> sel: array<u32>;
@group(0) @binding(8) var stamp_sampler: sampler;
@group(0) @binding(11) var pat_tex: texture_2d<f32>;
@group(0) @binding(12) var pat_smp: sampler;

fn pat_texel(x: f32, y: f32, dims: vec2<f32>) -> vec4<f32> {
    let hx = dims.x * 0.5;
    let hy = dims.y * 0.5;
    if (x < -hx || x >= hx || y < -hy || y >= hy) { return vec4<f32>(0.0); }
    let uv = vec2<f32>(x / dims.x + 0.5, y / dims.y + 0.5);
    return textureSampleLevel(pat_tex, pat_smp, uv, 0.0);
}

// Цвет и альфа узора для ЭТОГО отпечатка: образец растянут на диаметр и центрирован
// в центре отпечатка (как `PatternDab` в PhotoCraft/CPU), а не приклеен к холсту.
fn pattern_at(d: Dab, gx: i32, gy: i32) -> vec4<f32> {
    if (par.pf.x == 0u) { return vec4<f32>(1.0); }
    let dims = vec2<f32>(textureDimensions(pat_tex, 0));
    if (dims.x < 1.0 || dims.y < 1.0) { return vec4<f32>(1.0); }
    let rad = select(d.a.z, d.b.y, d.e.w > 0.0);
    let scale = max(dims.x, dims.y) / max(2.0 * rad, 1.0);
    let x = scale * (f32(gx) + 0.5 - d.a.x);
    let y = scale * (f32(gy) + 0.5 - d.a.y);
    let c = pat_texel(x, y, dims);
    if (c.w <= 0.0001) { return c; }
    let lo_x = -dims.x * 0.5 + 0.5;
    let hi_x = dims.x * 0.5 - 0.5;
    let lo_y = -dims.y * 0.5 + 0.5;
    let hi_y = dims.y * 0.5 - 0.5;
    let cx = clamp(x, lo_x, hi_x);
    let cy = clamp(y, lo_y, hi_y);
    let l = pat_texel(clamp(x - 1.0, lo_x, hi_x), cy, dims);
    let r = pat_texel(clamp(x + 1.0, lo_x, hi_x), cy, dims);
    let u = pat_texel(cx, clamp(y - 1.0, lo_y, hi_y), dims);
    let dn = pat_texel(cx, clamp(y + 1.0, lo_y, hi_y), dims);
    var w = c.w * 4.0;
    var sum = c.rgb * (c.w * 4.0);
    sum = sum + l.rgb * l.w + r.rgb * r.w + u.rgb * u.w + dn.rgb * dn.w;
    w = w + l.w + r.w + u.w + dn.w;
    let inv = 1.0 / max(w, 0.0001);
    return vec4<f32>(sum * inv, c.w);
}

fn tex_at(layer: i32, sw: i32, sh: i32, x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= sw || y >= sh) { return 0.0; }
    return f32(textureLoad(stamps, vec2<i32>(x, y), layer, 0).r);
}

fn sample_stamp(layer: i32, sw: i32, sh: i32, u: f32, v: f32) -> f32 {
    if (sw <= 0 || sh <= 0 || u < -0.5 || v < -0.5 || u >= f32(sw) + 0.5 || v >= f32(sh) + 0.5) { return 0.0; }
    let x = u - 0.5;
    let y = v - 0.5;
    let xf = floor(x);
    let yf = floor(y);
    let x0 = i32(xf);
    let y0 = i32(yf);
    let fx = x - xf;
    let fy = y - yf;
    let top = tex_at(layer, sw, sh, x0, y0) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0) * fx;
    let bottom = tex_at(layer, sw, sh, x0, y0 + 1) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0 + 1) * fx;
    return (top * (1.0 - fy) + bottom * fy) / 255.0;
}

fn profile_at(i: u32) -> f32 {
    let w = max(textureDimensions(stamps, 0).x, 1u);
    return bitcast<f32>(textureLoad(stamps, vec2<i32>(i32(i % w), i32(i / w)), 0, 0).r);
}
fn analytic_coverage(d: Dab, gx: i32, gy: i32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let dist = sqrt(cx * cx + cy * cy);
    let kind = u32(d.e.w);
    if (kind == 1u) {
        let len = i32(d.d.y);
        let u = max(min(dist, d.b.y) - d.a.z, 0.0);
        let t = u * (f32(len - 1) + 0.001) / d.b.x;
        let idx = clamp(i32(t), 0, len - 1);
        return profile_at(d.d.x + u32(idx));
    }
    if (kind == 2u) {
        let f = max(1.0 - max(dist - d.a.z, 0.0) / d.b.x, 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    if (kind == 3u) {
        let f = max(1.0 - dist * (1.0 / d.b.x), 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    return select(0.0, 1.0, dist <= d.b.y);
}
fn coverage(d: Dab, gx: i32, gy: i32, gl: u32) -> f32 {
    if (d.e.w > 0.0) { return analytic_coverage(d, gx, gy); }
    let r = max(d.a.z, 0.01);
    let k = f32(max(d.d.y, d.d.z)) / (2.0 * r);
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let u = (cx * d.a.w + cy * d.b.x) * k + f32(d.d.y) / 2.0;
    let v = (-cx * d.b.x + cy * d.a.w) * k / max(d.b.y, 0.01) + f32(d.d.z) / 2.0;
    let c = sample_stamp(i32(d.d.x), i32(d.d.y), i32(d.d.z), u, v);
    return grain_apply(c, gl, gx & 63, gy & 63, d.e);
}

@compute @workgroup_size(8, 8)
fn lay_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let tx = bitcast<i32>(job.j.x);
    let ty = bitcast<i32>(job.j.y);
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let gx = tx * 64 + lx;
    let gy = ty * 64 + ly;
    let p = u32(ly * 64 + lx);
    let idx = job.k.x * 4096u + p;
    let all = par.flags.y != 0u;
    var s = 32768u;
    if (!all) { s = sel[wg.x * 4096u + p]; }
    if (s == 0u) { return; }
    var any = false;
    for (var n = 0u; n < job.j.w; n = n + 1u) {
        let d = dabs[job.j.z + n];
        if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) {
            continue;
        }
        var c = coverage(d, gx, gy, job.k.w);
        if (c <= 0.0) { continue; }
        c = c * f32(s) / 32768.0;
        // Непрозрачность отпечатка уже решена по шагу и диаметру (как у круглой кисти):
        // каждый отпечаток добавляет свою долю, а не прыгает сразу к потолку плотности.
        let a = c * clamp(d.b.z, 0.0, 1.0);
        if (a <= 0.0) { continue; }
        any = true;
        let o = idx * 2u;
        let lo = pixels[o];
        let hi = pixels[o + 1u];
        let px = vec4<f32>(
            f32(lo & 65535u), f32(lo >> 16u),
            f32(hi & 65535u), f32(hi >> 16u)) / 32768.0;
        let base_src = select(par.paint, d.g, d.g.w >= 0.0);
        var src = base_src;
        if (par.pf.x != 0u) {
            let pt = pattern_at(d, gx, gy);
            src = vec4<f32>(pt.x * pt.w * base_src.w, pt.y * pt.w * base_src.w, pt.z * pt.w * base_src.w, pt.w * base_src.w);
        }
        var out = px + (src - px) * a;
        if (par.flags.x != 0u) {
            let olda = px.a;
            var scale = 0.0;
            if (out.a > 1e-9) { scale = olda / out.a; }
            out = vec4<f32>(out.rgb * scale, olda);
        }
        let qa = u32(clamp(out.a, 0.0, 1.0) * 32768.0 + 0.5);
        let qr = min(u32(clamp(out.r, 0.0, 1.0) * 32768.0 + 0.5), qa);
        let qg = min(u32(clamp(out.g, 0.0, 1.0) * 32768.0 + 0.5), qa);
        let qb = min(u32(clamp(out.b, 0.0, 1.0) * 32768.0 + 0.5), qa);
        pixels[o] = qr | (qg << 16u);
        pixels[o + 1u] = qb | (qa << 16u);
    }
    if (any) { atomicMax(&hits[wg.x], 1u); }
}
"#;

const SAMPLE_SHADER: &str = r#"
struct Dab {
    a: vec4<f32>, // x, y, r, cos
    b: vec4<f32>, // sin, ratio, opacity, density
    c: vec4<u32>, // x0, y0, x1, y1
    d: vec4<u32>, // layer, width, height, cap
    e: vec4<f32>, // зерно C3: плотность, сила яркости, сила маски плотности, 0
    f: vec4<f32>, // f.x — сила текстуры 1/256
    g: vec4<f32>, // своя краска отпечатка: rgb «premul» + плотность (w < 0 — общая краска пачки)
};
struct Job { j: vec4<u32>, k: vec4<u32> }; // j: tx,ty,first,count ; k: slot, src(0=paint,1=view), слой зерна (k.z)

@group(0) @binding(0) var<storage, read> dabs: array<Dab>;
@group(0) @binding(1) var<storage, read> jobs: array<Job>;
@group(0) @binding(2) var<storage, read> paint: array<u32>;
@group(0) @binding(3) var<storage, read> view: array<u32>;
@group(0) @binding(4) var<storage, read_write> sums: array<atomic<u32>>;
@group(0) @binding(5) var stamps: texture_2d_array<u32>;
var<workgroup> red: array<atomic<u32>, 5>;

fn tex_at(layer: i32, sw: i32, sh: i32, x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= sw || y >= sh) { return 0.0; }
    return f32(textureLoad(stamps, vec2<i32>(x, y), layer, 0).r);
}

fn sample_stamp(layer: i32, sw: i32, sh: i32, u: f32, v: f32) -> f32 {
    if (sw <= 0 || sh <= 0 || u < -0.5 || v < -0.5 || u >= f32(sw) + 0.5 || v >= f32(sh) + 0.5) { return 0.0; }
    let x = u - 0.5;
    let y = v - 0.5;
    let xf = floor(x);
    let yf = floor(y);
    let x0 = i32(xf);
    let y0 = i32(yf);
    let fx = x - xf;
    let fy = y - yf;
    let top = tex_at(layer, sw, sh, x0, y0) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0) * fx;
    let bottom = tex_at(layer, sw, sh, x0, y0 + 1) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0 + 1) * fx;
    return (top * (1.0 - fy) + bottom * fy) / 255.0;
}

fn profile_at(i: u32) -> f32 {
    let w = max(textureDimensions(stamps, 0).x, 1u);
    return bitcast<f32>(textureLoad(stamps, vec2<i32>(i32(i % w), i32(i / w)), 0, 0).r);
}
fn analytic_coverage(d: Dab, gx: i32, gy: i32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let dist = sqrt(cx * cx + cy * cy);
    let kind = u32(d.e.w);
    if (kind == 1u) {
        let len = i32(d.d.y);
        let u = max(min(dist, d.b.y) - d.a.z, 0.0);
        let t = u * (f32(len - 1) + 0.001) / d.b.x;
        let idx = clamp(i32(t), 0, len - 1);
        return profile_at(d.d.x + u32(idx));
    }
    if (kind == 2u) {
        let f = max(1.0 - max(dist - d.a.z, 0.0) / d.b.x, 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    if (kind == 3u) {
        let f = max(1.0 - dist * (1.0 / d.b.x), 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    return select(0.0, 1.0, dist <= d.b.y);
}
fn coverage(d: Dab, gx: i32, gy: i32, gl: u32) -> f32 {
    if (d.e.w > 0.0) { return analytic_coverage(d, gx, gy); }
    let r = max(d.a.z, 0.01);
    let k = f32(max(d.d.y, d.d.z)) / (2.0 * r);
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let u = (cx * d.a.w + cy * d.b.x) * k + f32(d.d.y) / 2.0;
    let v = (-cx * d.b.x + cy * d.a.w) * k / max(d.b.y, 0.01) + f32(d.d.z) / 2.0;
    let c = sample_stamp(i32(d.d.x), i32(d.d.y), i32(d.d.z), u, v);
    return grain_apply(c, gl, gx & 63, gy & 63, d.e);
}

@compute @workgroup_size(8, 8)
fn sample_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let tx = bitcast<i32>(job.j.x);
    let ty = bitcast<i32>(job.j.y);
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let gx = tx * 64 + lx;
    let gy = ty * 64 + ly;
    var covered = false;
    for (var n = 0u; n < job.j.w; n = n + 1u) {
        let d = dabs[job.j.z + n];
        if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) {
            continue;
        }
        if (coverage(d, gx, gy, job.k.z) > 0.0) {
            covered = true;
            break;
        }
    }
    let li = u32(lid.y) * 8u + u32(lid.x);
    if (li < 5u) { atomicStore(&red[li], 0u); }
    workgroupBarrier();
    if (covered) {
        let p = u32(ly * 64 + lx);
        let o = (job.k.x * 4096u + p) * 2u;
        var lo: u32;
        var hi: u32;
        if (job.k.y != 0u) {
            lo = view[o];
            hi = view[o + 1u];
        } else {
            lo = paint[o];
            hi = paint[o + 1u];
        }
        atomicAdd(&red[0], lo & 65535u);
        atomicAdd(&red[1], lo >> 16u);
        atomicAdd(&red[2], hi & 65535u);
        atomicAdd(&red[3], hi >> 16u);
        atomicAdd(&red[4], 1u);
    }
    workgroupBarrier();
    if (li == 0u) {
        if (atomicLoad(&red[4]) != 0u) {
            atomicAdd(&sums[wg.x * 8u + 0u], atomicLoad(&red[0]));
            atomicAdd(&sums[wg.x * 8u + 1u], atomicLoad(&red[1]));
            atomicAdd(&sums[wg.x * 8u + 2u], atomicLoad(&red[2]));
            atomicAdd(&sums[wg.x * 8u + 3u], atomicLoad(&red[3]));
            atomicAdd(&sums[wg.x * 8u + 4u], atomicLoad(&red[4]));
        }
    }
}
"#;

const PREVIEW_SHADER: &str = r#"
struct Job {
    a: vec4<u32>,        // tx, ty, слот плитки, 0
    n0: vec4<u32>,       // слоты соседей: (dx=-1,dy=-1),(0,-1),(1,-1)
    n1: vec4<u32>,       //                 (-1, 0),(0, 0),(1, 0)
    n2: vec4<u32>,       //                 (-1, 1),(0, 1),(1, 1)
};
struct Par { w: vec4<f32>, k: vec4<u32> }; // w: wet01, darken, saturation, 0 ; k.x: edge_d

@group(0) @binding(0) var<storage, read> jobs: array<Job>;
@group(0) @binding(1) var<storage, read> paint: array<u32>;
@group(0) @binding(2) var<storage, read> base: array<u32>;
@group(0) @binding(3) var<storage, read_write> view: array<u32>;
@group(0) @binding(4) var<storage, read_write> hits: array<atomic<u32>>;
@group(0) @binding(5) var<storage, read> cov: array<u32>;
@group(0) @binding(6) var<storage, read> pooled: array<f32>;
@group(0) @binding(7) var<uniform> par: Par;

fn cov_at(job: Job, lx: i32, ly: i32) -> u32 {
    var cx: i32 = 0;
    var cy: i32 = 0;
    var x = lx;
    var y = ly;
    if (x < 0) { cx = -1; x = x + 64; } else if (x >= 64) { cx = 1; x = x - 64; }
    if (y < 0) { cy = -1; y = y + 64; } else if (y >= 64) { cy = 1; y = y - 64; }
    var slot = 0xFFFFFFFFu;
    if (cy < 0) {
        if (cx < 0) { slot = job.n0.x; } else if (cx == 0) { slot = job.n0.y; } else { slot = job.n0.z; }
    } else if (cy == 0) {
        if (cx < 0) { slot = job.n1.x; } else if (cx == 0) { slot = job.n1.y; } else { slot = job.n1.z; }
    } else {
        if (cx < 0) { slot = job.n2.x; } else if (cx == 0) { slot = job.n2.y; } else { slot = job.n2.z; }
    }
    if (slot == 0xFFFFFFFFu) { return 0u; }
    let ci = u32(y * 64 + x);
    return min(cov[slot * 4096u + ci] & 65535u, 65535u);
}

fn hue_channel(p: f32, q: f32, t0: f32) -> f32 {
    let t = t0 - floor(t0);
    if (t < 1.0 / 6.0) { return p + (q - p) * 6.0 * t; }
    if (t < 0.5) { return q; }
    if (t < 2.0 / 3.0) { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
    return p;
}

fn hsl_to_rgb(h: f32, s0: f32, l0: f32) -> vec3<f32> {
    let hh = h - floor(h);
    let s = clamp(s0, 0.0, 1.0);
    let l = clamp(l0, 0.0, 1.0);
    if (s <= 1e-6) { return vec3<f32>(l, l, l); }
    var q = l + s - l * s;
    if (l < 0.5) { q = l * (1.0 + s); }
    let p = 2.0 * l - q;
    return vec3<f32>(
        clamp(hue_channel(p, q, hh + 1.0 / 3.0), 0.0, 1.0),
        clamp(hue_channel(p, q, hh), 0.0, 1.0),
        clamp(hue_channel(p, q, hh - 1.0 / 3.0), 0.0, 1.0));
}

fn wet_color(paint: vec3<f32>, b: vec4<f32>, edge: f32, wet: f32, darken: f32, saturation: f32) -> vec3<f32> {
    let e = clamp(edge, 0.0, 1.0);
    if (e <= 0.002 || wet <= 0.0001 || (darken <= 1e-4 && saturation <= 1e-4)) { return paint; }
    var c = paint;
    if (b.w > 0.002) {
        c = clamp(vec3<f32>(b.x / b.w, b.y / b.w, b.z / b.w), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let maxc = max(c.x, max(c.y, c.z));
    let minc = min(c.x, min(c.y, c.z));
    let l = (maxc + minc) * 0.5;
    let d = maxc - minc;
    var hsl = vec3<f32>(0.0, 0.0, clamp(l, 0.0, 1.0));
    if (abs(d) >= 1e-6) {
        var s = d / (maxc + minc);
        if (l > 0.5) { s = d / (2.0 - maxc - minc); }
        var h = (c.x - c.y) / d + 4.0;
        if (maxc == c.x) {
            h = (c.y - c.z) / d;
            if (c.y < c.z) { h = h + 6.0; }
        } else if (maxc == c.y) {
            h = (c.z - c.x) / d + 2.0;
        }
        hsl = vec3<f32>(clamp(h / 6.0, 0.0, 1.0), clamp(s, 0.0, 1.0), clamp(l, 0.0, 1.0));
    }
    let sat = clamp(hsl.y + saturation * 2.0, 0.0, 1.0);
    let light = clamp(hsl.z - darken * 2.0, 0.0, 1.0);
    let tone = hsl_to_rgb(hsl.x, sat, light);
    let effect = clamp(e * min(wet * 2.0, 1.0), 0.0, 1.0);
    return vec3<f32>(
        min(paint.x + (tone.x - paint.x) * effect, paint.x),
        min(paint.y + (tone.y - paint.y) * effect, paint.y),
        min(paint.z + (tone.z - paint.z) * effect, paint.z));
}

@compute @workgroup_size(8, 8)
fn preview_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let p = u32(ly * 64 + lx);
    let o = (job.a.z * 4096u + p) * 2u;
    let plo = paint[o];
    let phi = paint[o + 1u];
    let px = vec4<u32>(plo & 65535u, plo >> 16u, phi & 65535u, phi >> 16u);
    var outp = px;
    let r = i32(par.k.x);
    let a_q = cov_at(job, lx, ly);
    if (a_q > 3u && px.w != 0u) {
        let kk = 32768.0;
        let a = f32(a_q) / kk;
        let alpha = f32(px.w) / kk;
        let pcol = vec3<f32>(f32(px.x) / kk / alpha, f32(px.y) / kk / alpha, f32(px.z) / kk / alpha);
        let blo = base[o];
        let bhi = base[o + 1u];
        let bb = vec4<f32>(f32(blo & 65535u), f32(blo >> 16u), f32(bhi & 65535u), f32(bhi >> 16u)) / kk;
        let around = 0.25 * (f32(cov_at(job, lx + r, ly)) + f32(cov_at(job, lx - r, ly)) + f32(cov_at(job, lx, ly + r)) + f32(cov_at(job, lx, ly - r))) / kk;
        let edge = clamp((clamp(a, 0.0, 1.0) - around) * 2.0, 0.0, 1.0);
        let wet = par.w.x;
        let base_a = a * ((1.0 - wet) + wet * pooled[a_q]);
        var rim = a * (1.0 + 3.0 * wet);
        if (rim > 1.0) { rim = 1.0; }
        let out_a = clamp(base_a + edge * (rim - base_a), 0.0, 1.0);
        if (abs(out_a - a) >= 0.002 || edge >= 0.002 || abs(alpha - a) >= 0.002) {
            let tinted = wet_color(pcol, bb, edge, wet, par.w.y, par.w.z);
            let out_alpha = clamp(out_a + bb.w * (1.0 - out_a), 0.0, 1.0);
            let alpha_q = u32(out_alpha * kk + 0.5);
            let rq = min(u32(clamp(tinted.x * out_a + bb.x * (1.0 - out_a), 0.0, 1.0) * kk + 0.5), alpha_q);
            let gq = min(u32(clamp(tinted.y * out_a + bb.y * (1.0 - out_a), 0.0, 1.0) * kk + 0.5), alpha_q);
            let bq = min(u32(clamp(tinted.z * out_a + bb.z * (1.0 - out_a), 0.0, 1.0) * kk + 0.5), alpha_q);
            outp = vec4<u32>(rq, gq, bq, alpha_q);
        }
    }
    let old_lo = view[o];
    let old_hi = view[o + 1u];
    let old = vec4<u32>(old_lo & 65535u, old_lo >> 16u, old_hi & 65535u, old_hi >> 16u);
    view[o] = outp.x | (outp.y << 16u);
    view[o + 1u] = outp.z | (outp.w << 16u);
    if (any(outp != old)) { atomicMax(&hits[wg.x], 1u); }
}
"#;

const WET_PLAIN_SHADER: &str = r#"
struct Job {
    a: vec4<u32>,
    n0: vec4<u32>,
    n1: vec4<u32>,
    n2: vec4<u32>,
};
struct Par { w: vec4<f32>, k: vec4<u32>, po: vec4<f32>, pf: vec4<u32> };

@group(0) @binding(0) var<storage, read> jobs: array<Job>;
@group(0) @binding(1) var<storage, read> base: array<u32>;
@group(0) @binding(2) var<storage, read_write> view: array<u32>;
@group(0) @binding(3) var<storage, read_write> hits: array<atomic<u32>>;
@group(0) @binding(4) var<storage, read> cov: array<u32>;
@group(0) @binding(5) var<storage, read> pooled: array<f32>;
@group(0) @binding(6) var<uniform> par: Par;
@group(0) @binding(7) var pat_tex: texture_2d<f32>;
@group(0) @binding(8) var pat_smp: sampler;
@group(0) @binding(9) var<storage, read> pigment: array<u32>;

fn pattern_at(gx: i32, gy: i32) -> vec4<f32> {
    if (par.pf.x == 0u) { return vec4<f32>(1.0); }
    let uv = (vec2<f32>(f32(gx) + 0.5, f32(gy) + 0.5) - par.po.xy) / par.po.zw + vec2<f32>(0.5);
    return textureSampleLevel(pat_tex, pat_smp, uv, 0.0);
}

fn cov_at(job: Job, lx: i32, ly: i32) -> u32 {
    var cx: i32 = 0;
    var cy: i32 = 0;
    var x = lx;
    var y = ly;
    if (x < 0) { cx = -1; x = x + 64; } else if (x >= 64) { cx = 1; x = x - 64; }
    if (y < 0) { cy = -1; y = y + 64; } else if (y >= 64) { cy = 1; y = y - 64; }
    var slot = 0xFFFFFFFFu;
    if (cy < 0) {
        if (cx < 0) { slot = job.n0.x; } else if (cx == 0) { slot = job.n0.y; } else { slot = job.n0.z; }
    } else if (cy == 0) {
        if (cx < 0) { slot = job.n1.x; } else if (cx == 0) { slot = job.n1.y; } else { slot = job.n1.z; }
    } else {
        if (cx < 0) { slot = job.n2.x; } else if (cx == 0) { slot = job.n2.y; } else { slot = job.n2.z; }
    }
    if (slot == 0xFFFFFFFFu) { return 0u; }
    let ci = u32(y * 64 + x);
    return min(cov[slot * 4096u + ci] & 65535u, 65535u);
}

fn hue_channel(p: f32, q: f32, t0: f32) -> f32 {
    let t = t0 - floor(t0);
    if (t < 1.0 / 6.0) { return p + (q - p) * 6.0 * t; }
    if (t < 0.5) { return q; }
    if (t < 2.0 / 3.0) { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
    return p;
}

fn hsl_to_rgb(h: f32, s0: f32, l0: f32) -> vec3<f32> {
    let hh = h - floor(h);
    let s = clamp(s0, 0.0, 1.0);
    let l = clamp(l0, 0.0, 1.0);
    if (s <= 1e-6) { return vec3<f32>(l, l, l); }
    var q = l + s - l * s;
    if (l < 0.5) { q = l * (1.0 + s); }
    let p = 2.0 * l - q;
    return vec3<f32>(
        clamp(hue_channel(p, q, hh + 1.0 / 3.0), 0.0, 1.0),
        clamp(hue_channel(p, q, hh), 0.0, 1.0),
        clamp(hue_channel(p, q, hh - 1.0 / 3.0), 0.0, 1.0));
}

fn wet_color(paint: vec3<f32>, b: vec4<f32>, edge: f32, wet: f32, darken: f32, saturation: f32) -> vec3<f32> {
    let e = clamp(edge, 0.0, 1.0);
    if (e <= 0.002 || wet <= 0.0001 || (darken <= 1e-4 && saturation <= 1e-4)) { return paint; }
    var c = paint;
    if (b.w > 0.002) {
        c = clamp(vec3<f32>(b.x / b.w, b.y / b.w, b.z / b.w), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let maxc = max(c.x, max(c.y, c.z));
    let minc = min(c.x, min(c.y, c.z));
    let l = (maxc + minc) * 0.5;
    let d = maxc - minc;
    var hsl = vec3<f32>(0.0, 0.0, clamp(l, 0.0, 1.0));
    if (abs(d) >= 1e-6) {
        var s = d / (maxc + minc);
        if (l > 0.5) { s = d / (2.0 - maxc - minc); }
        var h = (c.x - c.y) / d + 4.0;
        if (maxc == c.x) {
            h = (c.y - c.z) / d;
            if (c.y < c.z) { h = h + 6.0; }
        } else if (maxc == c.y) {
            h = (c.z - c.x) / d + 2.0;
        }
        hsl = vec3<f32>(clamp(h / 6.0, 0.0, 1.0), clamp(s, 0.0, 1.0), clamp(l, 0.0, 1.0));
    }
    let sat = clamp(hsl.y + saturation * 2.0, 0.0, 1.0);
    let light = clamp(hsl.z - darken * 2.0, 0.0, 1.0);
    let tone = hsl_to_rgb(hsl.x, sat, light);
    let effect = clamp(e * min(wet * 2.0, 1.0), 0.0, 1.0);
    return vec3<f32>(
        min(paint.x + (tone.x - paint.x) * effect, paint.x),
        min(paint.y + (tone.y - paint.y) * effect, paint.y),
        min(paint.z + (tone.z - paint.z) * effect, paint.z));
}

fn c_dodge(b: f32, s: f32) -> f32 {
    if (b <= 0.0) { return 0.0; }
    if (s >= 1.0) { return 1.0; }
    return min(b / (1.0 - s), 1.0);
}

fn c_burn(b: f32, s: f32) -> f32 {
    if (b >= 1.0) { return 1.0; }
    if (s <= 0.0) { return 0.0; }
    return 1.0 - min((1.0 - b) / s, 1.0);
}

fn bchannel(mode: u32, b: f32, s: f32) -> f32 {
    if (mode == 0u) { return s; }
    if (mode == 1u) { return b * s; }
    if (mode == 2u) { return b + s - b * s; }
    if (mode == 3u) {
        if (b <= 0.5) { return s * 2.0 * b; }
        let t = 2.0 * b - 1.0;
        return s + t - s * t;
    }
    if (mode == 4u) { return min(b, s); }
    if (mode == 5u) { return max(b, s); }
    if (mode == 6u) { return c_dodge(b, s); }
    if (mode == 7u) { return c_burn(b, s); }
    if (mode == 8u) { return min(b + s, 1.0); }
    if (mode == 9u) { return max(b + s - 1.0, 0.0); }
    if (mode == 10u) {
        if (s <= 0.5) { return b * 2.0 * s; }
        let t = 2.0 * s - 1.0;
        return b + t - b * t;
    }
    if (mode == 11u) {
        if (s <= 0.5) { return b - (1.0 - 2.0 * s) * b * (1.0 - b); }
        var d = sqrt(b);
        if (b <= 0.25) { d = ((16.0 * b - 12.0) * b + 4.0) * b; }
        return b + (2.0 * s - 1.0) * (d - b);
    }
    if (mode == 12u) { return abs(b - s); }
    if (mode == 13u) { return b + s - 2.0 * b * s; }
    if (mode == 14u) { return max(b - s, 0.0); }
    if (mode == 15u) {
        if (s <= 0.0) { return 1.0; }
        return min(b / s, 1.0);
    }
    if (mode == 16u) { return min(b + s, 1.0); }
    if (mode == 17u) { return max(b + s - 1.0, 0.0); }
    if (mode == 23u || mode == 24u) {
        if (s <= 0.5) { return c_burn(b, 2.0 * s); }
        return c_dodge(b, 2.0 * s - 1.0);
    }
    if (mode == 25u) { return clamp(b + 2.0 * s - 1.0, 0.0, 1.0); }
    if (mode == 26u) {
        if (s <= 0.5) { return min(b, 2.0 * s); }
        return max(b, 2.0 * s - 1.0);
    }
    if (mode == 27u) {
        if (b + s >= 1.0) { return 1.0; }
        return 0.0;
    }
    return select(min(b, s), max(b, s), mode == 19u);
}

fn blend_composite(mode: u32, dst: vec4<f32>, src: vec4<f32>, opacity: f32) -> vec4<f32> {
    let sa = src.w * opacity;
    if (sa <= 0.0) { return dst; }
    let da = dst.w;
    let out_a = sa + da - sa * da;
    if (mode == 16u) {
        let c = min(dst.xyz + src.xyz * opacity, vec3<f32>(out_a));
        return vec4<f32>(c, out_a);
    }
    if (mode == 17u && da > 0.0) {
        let lack = vec3<f32>(sa) - src.xyz * opacity;
        let c = max(dst.xyz - lack * da, vec3<f32>(0.0)) + src.xyz * opacity * (1.0 - da);
        return vec4<f32>(c, out_a);
    }
    if ((mode == 20u || mode == 21u || mode == 22u || mode == 23u) && da > 0.0) {
        var base = 25u;
        var neutral = 0.5;
        if (mode == 21u) { base = 7u; neutral = 1.0; }
        else if (mode == 22u) { base = 6u; neutral = 0.0; }
        else if (mode == 23u) { base = 24u; neutral = 0.5; }
        let sp = src.xyz / src.w;
        let s = vec3<f32>(neutral) + (sp - vec3<f32>(neutral)) * sa;
        let b = dst.xyz / da;
        let mixed = vec3<f32>(bchannel(base, b.x, s.x), bchannel(base, b.y, s.y), bchannel(base, b.z, s.z));
        let c = vec3<f32>(sa * (1.0 - da)) * sp + da * mixed;
        return vec4<f32>(c, out_a);
    }
    if ((mode == 18u || mode == 19u) && da > 0.0) {
        let b = dst.xyz / da;
        let s = src.xyz / src.w;
        let lb = 0.30 * b.x + 0.59 * b.y + 0.11 * b.z;
        let ls = 0.30 * s.x + 0.59 * s.y + 0.11 * s.z;
        let take_src = ((ls < lb) == (mode == 18u));
        let mixed = select(b, s, take_src);
        let c = sa * (1.0 - da) * s + da * (1.0 - sa) * b + sa * da * mixed;
        return vec4<f32>(c, out_a);
    }
    if (mode == 0u || da <= 0.0) {
        let c = src.xyz * opacity + dst.xyz * (1.0 - sa);
        return vec4<f32>(c, out_a);
    }
    let s = src.xyz / src.w;
    let b = dst.xyz / da;
    let mixed = vec3<f32>(bchannel(mode, b.x, s.x), bchannel(mode, b.y, s.y), bchannel(mode, b.z, s.z));
    let c = vec3<f32>(sa * (1.0 - da)) * s + vec3<f32>(da * (1.0 - sa)) * b + vec3<f32>(sa * da) * mixed;
    return vec4<f32>(c, out_a);
}

@compute @workgroup_size(8, 8)
fn wet_plain_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let gx = bitcast<i32>(job.a.x) * 64 + lx;
    let gy = bitcast<i32>(job.a.y) * 64 + ly;
    let p = u32(ly * 64 + lx);
    let o = (job.a.z * 4096u + p) * 2u;
    let blo = base[o];
    let bhi = base[o + 1u];
    let px = vec4<u32>(blo & 65535u, blo >> 16u, bhi & 65535u, bhi >> 16u);
    var outp = px;
    let a_q = cov_at(job, lx, ly);
    let has_pat = par.pf.x != 0u;
    // Узор уже разложен по отпечаткам в `v.paint` (накопитель пигмента): здесь только
    // берём готовый цвет этого пикселя и долю прозрачности образца.
    var pt = vec4<f32>(1.0);
    var pat_a = 1.0;
    if (has_pat) {
        let po = (job.a.z * 4096u + p) * 2u;
        let plo = pigment[po];
        let phi = pigment[po + 1u];
        let pig = vec4<f32>(f32(plo & 65535u), f32(plo >> 16u), f32(phi & 65535u), f32(phi >> 16u)) / 32768.0;
        if (pig.w > 1e-6) {
            pt = vec4<f32>(pig.x / pig.w, pig.y / pig.w, pig.z / pig.w, pig.w);
            let sa = max(f32(a_q) / 32768.0, 1e-6);
            pat_a = clamp(pig.w / sa, 0.0, 1.0);
        } else {
            pt = vec4<f32>(0.0);
            pat_a = 0.0;
        }
    }
    if (par.w.x <= 0.0) {
        // Обычное наложение покрытия (без влажного края): точная целочисленная формула
        // `mask_into_tile`, чтобы результат совпадал с процессором до единицы 1/32768.
        if (a_q > 0u) {
            let inv = 32768u - a_q;
            let packed = par.k.z;
            let flags = par.k.w;
            let erase_on = (flags & 255u) != 0u;
            let mode = flags >> 8u;
            if (erase_on) {
                // Ластик: та же целочисленная формула `mask_into_tile` (все каналы умножаются
                // на 1 − m с округлением к ближайшему), только в шейдере.
                outp = vec4<u32>(
                    (px.x * inv + 16384u) / 32768u,
                    (px.y * inv + 16384u) / 32768u,
                    (px.z * inv + 16384u) / 32768u,
                    (px.w * inv + 16384u) / 32768u);
            } else if (has_pat) {
                // Узор с холста: на каждый пиксель свой цвет и своя альфа образца.
                if (!(par.k.y != 0u && px.w == 0u)) {
                    let dst = vec4<f32>(f32(px.x), f32(px.y), f32(px.z), f32(px.w)) / 32768.0;
                    let src = vec4<f32>(pt.x * pt.w, pt.y * pt.w, pt.z * pt.w, pt.w);
                    var out = blend_composite(select(mode - 1u, 0u, mode == 0u), dst, src, f32(a_q) / 32768.0);
                    if (par.k.y != 0u) {
                        let olda = dst.w;
                        var sc = 0.0;
                        if (out.w > 1e-9) { sc = olda / out.w; }
                        out = vec4<f32>(out.x * sc, out.y * sc, out.z * sc, olda);
                    }
                    let qa = u32(clamp(out.w, 0.0, 1.0) * 32768.0 + 0.5);
                    let qr = min(u32(clamp(out.x, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    let qg = min(u32(clamp(out.y, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    let qb = min(u32(clamp(out.z, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    outp = vec4<u32>(qr, qg, qb, qa);
                }
            } else if (mode != 0u) {
                if (!(par.k.y != 0u && px.w == 0u)) {
                    let dst = vec4<f32>(f32(px.x), f32(px.y), f32(px.z), f32(px.w)) / 32768.0;
                    let src = vec4<f32>(f32(packed & 255u), f32((packed >> 8u) & 255u), f32((packed >> 16u) & 255u), 255.0) / 255.0;
                    var out = blend_composite(mode - 1u, dst, src, f32(a_q) / 32768.0);
                    if (par.k.y != 0u) {
                        let olda = dst.w;
                        var sc = 0.0;
                        if (out.w > 1e-9) { sc = olda / out.w; }
                        out = vec4<f32>(out.x * sc, out.y * sc, out.z * sc, olda);
                    }
                    let qa = u32(clamp(out.w, 0.0, 1.0) * 32768.0 + 0.5);
                    let qr = min(u32(clamp(out.x, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    let qg = min(u32(clamp(out.y, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    let qb = min(u32(clamp(out.z, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    outp = vec4<u32>(qr, qg, qb, qa);
                }
            } else {
                let cr = ((packed & 255u) * 32768u + 127u) / 255u;
                let cg = (((packed >> 8u) & 255u) * 32768u + 127u) / 255u;
                let cb = (((packed >> 16u) & 255u) * 32768u + 127u) / 255u;
                if (par.k.y != 0u) {
                    let pa = px.w;
                    let sr = cr * pa / 32768u;
                    let sg = cg * pa / 32768u;
                    let sb = cb * pa / 32768u;
                    outp = vec4<u32>(
                        min((sr * a_q + px.x * inv + 16384u) / 32768u, 32768u),
                        min((sg * a_q + px.y * inv + 16384u) / 32768u, 32768u),
                        min((sb * a_q + px.z * inv + 16384u) / 32768u, 32768u),
                        px.w);
                } else {
                    let alpha = min(a_q + (px.w * inv + 16384u) / 32768u, 32768u);
                    outp = vec4<u32>(
                        min((cr * a_q + px.x * inv + 16384u) / 32768u, 32768u),
                        min((cg * a_q + px.y * inv + 16384u) / 32768u, 32768u),
                        min((cb * a_q + px.z * inv + 16384u) / 32768u, 32768u),
                        alpha);
                }
            }
        }
    } else if (a_q > 3u) {
        let kk = 32768.0;
        let a = f32(a_q) / kk;
        let r = i32(par.k.x);
        let around = 0.25 * (f32(cov_at(job, lx + r, ly)) + f32(cov_at(job, lx - r, ly)) + f32(cov_at(job, lx, ly + r)) + f32(cov_at(job, lx, ly - r))) / kk;
        let edge = clamp((clamp(a, 0.0, 1.0) - around) * 2.0, 0.0, 1.0);
        let wets = par.w.x;
        let base_a = a * ((1.0 - wets) + wets * pooled[a_q]);
        var rim = a * (1.0 + 3.0 * wets);
        if (rim > 1.0) { rim = 1.0; }
        let out_a = clamp(base_a + edge * (rim - base_a), 0.0, 1.0);
        let dst = vec4<f32>(f32(px.x), f32(px.y), f32(px.z), f32(px.w)) / kk;
        let packed = par.k.z;
        let base_paint = vec3<f32>(f32(packed & 255u), f32((packed >> 8u) & 255u), f32((packed >> 16u) & 255u)) / 255.0;
        let paint = select(base_paint, pt.xyz, has_pat);
        let pat_a = select(1.0, pat_a, has_pat);
        let color = wet_color(paint, dst, edge, wets, par.w.y, par.w.z);
        let eff_a = clamp(out_a * pat_a, 0.0, 1.0);
        if (par.k.y != 0u) {
            let pa = dst.w;
            let rq = min(u32(clamp(color.x * pa * eff_a + dst.x * (1.0 - eff_a), 0.0, 1.0) * kk + 0.5), u32(pa * kk + 0.5));
            let gq = min(u32(clamp(color.y * pa * eff_a + dst.y * (1.0 - eff_a), 0.0, 1.0) * kk + 0.5), u32(pa * kk + 0.5));
            let bq = min(u32(clamp(color.z * pa * eff_a + dst.z * (1.0 - eff_a), 0.0, 1.0) * kk + 0.5), u32(pa * kk + 0.5));
            outp = vec4<u32>(rq, gq, bq, px.w);
        } else {
            let out_alpha = clamp(eff_a + dst.w * (1.0 - eff_a), 0.0, 1.0);
            let alpha_q = u32(out_alpha * kk + 0.5);
            let rq = min(u32(clamp(color.x * eff_a + dst.x * (1.0 - eff_a), 0.0, 1.0) * kk + 0.5), alpha_q);
            let gq = min(u32(clamp(color.y * eff_a + dst.y * (1.0 - eff_a), 0.0, 1.0) * kk + 0.5), alpha_q);
            let bq = min(u32(clamp(color.z * eff_a + dst.z * (1.0 - eff_a), 0.0, 1.0) * kk + 0.5), alpha_q);
            outp = vec4<u32>(rq, gq, bq, alpha_q);
        }
    }
    let old_lo = view[o];
    let old_hi = view[o + 1u];
    let old = vec4<u32>(old_lo & 65535u, old_lo >> 16u, old_hi & 65535u, old_hi >> 16u);
    view[o] = outp.x | (outp.y << 16u);
    view[o + 1u] = outp.z | (outp.w << 16u);
    if (any(outp != old)) { atomicMax(&hits[wg.x], 1u); }
}
"#;
/// «Акварель» (water_blur) на видеокарте: клетки сетки уменьшенной копии, которые лежат в
/// paint-слябе, пересчитываются из него (остальные пришли с процессора).
const BLUR_TILE_SHADER: &str = r#"
struct Job { a: vec4<u32> }; // slot, cell_x0 (i32), cell_y0 (i32), 0
struct Par { g: vec4<i32> }; // w, h, k (1/2/4/8), side (64/k)

@group(0) @binding(0) var<storage, read> jobs: array<Job>;
@group(0) @binding(1) var<storage, read> paint: array<u32>;
@group(0) @binding(2) var<storage, read_write> grid: array<u32>;
@group(0) @binding(3) var<uniform> par: Par;

@compute @workgroup_size(8, 8)
fn tile_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let k = u32(par.g.z);
    let side = u32(par.g.w);
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    if (lx >= i32(side) || ly >= i32(side)) { return; }
    let cx = bitcast<i32>(job.a.y) + lx;
    let cy = bitcast<i32>(job.a.z) + ly;
    let w = par.g.x;
    let h = par.g.y;
    if (cx < 0 || cy < 0 || cx >= w || cy >= h) { return; }
    let slot = job.a.x;
    let px0 = u32(lx) * k;
    let py0 = u32(ly) * k;
    var sum = vec4<u32>(0u);
    for (var yy = 0u; yy < k; yy = yy + 1u) {
        for (var xx = 0u; xx < k; xx = xx + 1u) {
            let o = (slot * 4096u + (py0 + yy) * 64u + (px0 + xx)) * 2u;
            let lo = paint[o];
            let hi = paint[o + 1u];
            sum = sum + vec4<u32>(lo & 65535u, lo >> 16u, hi & 65535u, hi >> 16u);
        }
    }
    let kk = k * k;
    let q = (sum * 32u + vec4<u32>(kk / 2u)) / vec4<u32>(kk);
    let go = (u32(cy) * u32(w) + u32(cx)) * 4u;
    grid[go] = q.x;
    grid[go + 1u] = q.y;
    grid[go + 2u] = q.z;
    grid[go + 3u] = q.w;
}
"#;

/// Скользящее среднее по строкам/столбцам сетки размытия (края повторяются), точно в Q20.
const BLUR_BOX_SHADER: &str = r#"
struct Par { g: vec4<u32> }; // w, h, r, dir (0 — строки, 1 — столбцы)

@group(0) @binding(0) var<storage, read> src: array<u32>;
@group(0) @binding(1) var<storage, read_write> dst: array<u32>;
@group(0) @binding(2) var<uniform> par: Par;

fn get_cell(line: u32, pos: i32, len: i32, w: u32, dir: u32) -> vec4<i32> {
    let c = clamp(pos, 0, len - 1);
    var o: u32;
    if (dir == 0u) { o = (line * w + u32(c)) * 4u; }
    else { o = (u32(c) * w + line) * 4u; }
    return vec4<i32>(i32(src[o]), i32(src[o + 1u]), i32(src[o + 2u]), i32(src[o + 3u]));
}
fn put_cell(line: u32, pos: i32, len: i32, w: u32, dir: u32, v: vec4<i32>) {
    var o: u32;
    if (dir == 0u) { o = (line * w + u32(pos)) * 4u; }
    else { o = (u32(pos) * w + line) * 4u; }
    dst[o] = u32(v.x);
    dst[o + 1u] = u32(v.y);
    dst[o + 2u] = u32(v.z);
    dst[o + 3u] = u32(v.w);
}

@compute @workgroup_size(64)
fn box_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let w = i32(par.g.x);
    let h = i32(par.g.y);
    let r = i32(par.g.z);
    let dir = par.g.w;
    let lines = select(w, h, dir == 0u);
    let len = select(h, w, dir == 0u);
    let line = i32(wg.x) * 64 + i32(lid.x);
    if (line >= lines) { return; }
    let n = 2 * r + 1;
    var sum = vec4<i32>(0);
    for (var j = -r; j <= r; j = j + 1) {
        sum = sum + get_cell(u32(line), j, len, par.g.x, dir);
    }
    let vn = vec4<i32>(n);
    let half = vec4<i32>(n / 2);
    for (var i = 0; i < len; i = i + 1) {
        put_cell(u32(line), i, len, par.g.x, dir, (sum + half) / vn);
        sum = sum - get_cell(u32(line), i - r, len, par.g.x, dir) + get_cell(u32(line), i + r + 1, len, par.g.x, dir);
    }
}
"#;

/// Возврат размытой копии в чистую краску (water_blur): `a = вес`, `lay(px, blur, a, false)`.
const BLUR_APPLY_SHADER: &str = r#"
struct Dab {
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<u32>,
    d: vec4<u32>,
    e: vec4<f32>, // зерно C3: плотность, сила яркости, сила маски плотности, 0
    f: vec4<f32>, // f.x — сила текстуры 1/256
    g: vec4<f32>, // своя краска отпечатка: rgb «premul» + плотность (w < 0 — общая краска пачки)
};
struct Job { j: vec4<u32>, k: vec4<u32> };
struct Par {
    a: vec4<f32>, // lx0, ly0, f32(w), f32(h)
    b: vec4<f32>, // f32(k), 0, 0, 0
    c: vec4<u32>, // hit_mode (0 — по номеру задания, 1 — по слоту), 0, 0, 0
};

@group(0) @binding(0) var<storage, read> dabs: array<Dab>;
@group(0) @binding(1) var<storage, read> jobs: array<Job>;
@group(0) @binding(2) var<storage, read_write> paint: array<u32>;
@group(0) @binding(3) var<storage, read> grid: array<u32>;
@group(0) @binding(4) var<storage, read_write> hits: array<atomic<u32>>;
@group(0) @binding(5) var stamps: texture_2d_array<u32>;
@group(0) @binding(6) var<uniform> par: Par;

fn tex_at(layer: i32, sw: i32, sh: i32, x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= sw || y >= sh) { return 0.0; }
    return f32(textureLoad(stamps, vec2<i32>(x, y), layer, 0).r);
}
fn sample_stamp(layer: i32, sw: i32, sh: i32, u: f32, v: f32) -> f32 {
    if (sw <= 0 || sh <= 0 || u < -0.5 || v < -0.5 || u >= f32(sw) + 0.5 || v >= f32(sh) + 0.5) { return 0.0; }
    let x = u - 0.5;
    let y = v - 0.5;
    let xf = floor(x);
    let yf = floor(y);
    let x0 = i32(xf);
    let y0 = i32(yf);
    let fx = x - xf;
    let fy = y - yf;
    let top = tex_at(layer, sw, sh, x0, y0) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0) * fx;
    let bottom = tex_at(layer, sw, sh, x0, y0 + 1) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0 + 1) * fx;
    return (top * (1.0 - fy) + bottom * fy) / 255.0;
}
fn profile_at(i: u32) -> f32 {
    let w = max(textureDimensions(stamps, 0).x, 1u);
    return bitcast<f32>(textureLoad(stamps, vec2<i32>(i32(i % w), i32(i / w)), 0, 0).r);
}
fn analytic_coverage(d: Dab, gx: i32, gy: i32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let dist = sqrt(cx * cx + cy * cy);
    let kind = u32(d.e.w);
    if (kind == 1u) {
        let len = i32(d.d.y);
        let u = max(min(dist, d.b.y) - d.a.z, 0.0);
        let t = u * (f32(len - 1) + 0.001) / d.b.x;
        let idx = clamp(i32(t), 0, len - 1);
        return profile_at(d.d.x + u32(idx));
    }
    if (kind == 2u) {
        let f = max(1.0 - max(dist - d.a.z, 0.0) / d.b.x, 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    if (kind == 3u) {
        let f = max(1.0 - dist * (1.0 / d.b.x), 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    return select(0.0, 1.0, dist <= d.b.y);
}
fn coverage(d: Dab, gx: i32, gy: i32, gl: u32) -> f32 {
    if (d.e.w > 0.0) { return analytic_coverage(d, gx, gy); }
    let r = max(d.a.z, 0.01);
    let k = f32(max(d.d.y, d.d.z)) / (2.0 * r);
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let u = (cx * d.a.w + cy * d.b.x) * k + f32(d.d.y) / 2.0;
    let v = (-cx * d.b.x + cy * d.a.w) * k / max(d.b.y, 0.01) + f32(d.d.z) / 2.0;
    let c = sample_stamp(i32(d.d.x), i32(d.d.y), i32(d.d.z), u, v);
    return grain_apply(c, gl, gx & 63, gy & 63, d.e);
}
fn gcell(cx: i32, cy: i32) -> vec4<f32> {
    let w = i32(par.a.z);
    let h = i32(par.a.w);
    let x = clamp(cx, 0, w - 1);
    let y = clamp(cy, 0, h - 1);
    let o = (u32(y) * u32(w) + u32(x)) * 4u;
    return vec4<f32>(f32(grid[o]), f32(grid[o + 1u]), f32(grid[o + 2u]), f32(grid[o + 3u])) * (1.0 / 1048576.0);
}

@compute @workgroup_size(8, 8)
fn apply_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let tx = bitcast<i32>(job.j.x);
    let ty = bitcast<i32>(job.j.y);
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let gx = tx * 64 + lx;
    let gy = ty * 64 + ly;
    var w = 0.0;
    for (var n = 0u; n < job.j.w; n = n + 1u) {
        let d = dabs[job.j.z + n];
        if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) { continue; }
        let c = coverage(d, gx, gy, job.k.w);
        if (c > 0.0) { w = w + (1.0 - w) * c; }
    }
    if (w <= 0.0) { return; }
    let k = par.b.x;
    let u = (f32(gx) + 0.5) / k - 0.5 - par.a.x;
    let v = (f32(gy) + 0.5) / k - 0.5 - par.a.y;
    var blur = vec4<f32>(0.0);
    if (k == 1.0) {
        blur = gcell(i32(floor(u + 0.5)), i32(floor(v + 0.5)));
    } else {
        let fx = floor(u);
        let fy = floor(v);
        let i = i32(fx);
        let j = i32(fy);
        let fu = u - fx;
        let fv = v - fy;
        let a = gcell(i, j);
        let b = gcell(i + 1, j);
        let c = gcell(i, j + 1);
        let e = gcell(i + 1, j + 1);
        let top = a + (b - a) * fu;
        let bot = c + (e - c) * fu;
        blur = top + (bot - top) * fv;
    }
    let idx = job.k.x * 4096u + u32(ly * 64 + lx);
    let o = idx * 2u;
    let lo = paint[o];
    let hi = paint[o + 1u];
    let px = vec4<f32>(f32(lo & 65535u), f32(lo >> 16u), f32(hi & 65535u), f32(hi >> 16u)) / 32768.0;
    let out = px + (blur - px) * w;
    let qa = u32(clamp(out.a, 0.0, 1.0) * 32768.0 + 0.5);
    let qr = min(u32(clamp(out.r, 0.0, 1.0) * 32768.0 + 0.5), qa);
    let qg = min(u32(clamp(out.g, 0.0, 1.0) * 32768.0 + 0.5), qa);
    let qb = min(u32(clamp(out.b, 0.0, 1.0) * 32768.0 + 0.5), qa);
    if (qr != (lo & 65535u) || qg != (lo >> 16u) || qb != (hi & 65535u) || qa != (hi >> 16u)) {
        paint[o] = qr | (qg << 16u);
        paint[o + 1u] = qb | (qa << 16u);
        if (par.c.x == 0u) { atomicMax(&hits[wg.x], 1u); } else { atomicMax(&hits[job.k.x], 1u); }
    }
}
"#;

/// Начальное окно запаса «小p»: копия пикселей холста из paint-сляба.
const XIAOP_INIT_SHADER: &str = r#"
struct Job { a: vec4<u32> }; // slot, tx, ty, 0
struct Par { w: vec4<i32> }; // wx0, wy0, side, 0

@group(0) @binding(0) var<storage, read> jobs: array<Job>;
@group(0) @binding(1) var<storage, read> paint: array<u32>;
@group(0) @binding(2) var<storage, read_write> carry: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> par: Par;

@compute @workgroup_size(8, 8)
fn init_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let tx = bitcast<i32>(job.a.y);
    let ty = bitcast<i32>(job.a.z);
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let gx = tx * 64 + lx;
    let gy = ty * 64 + ly;
    let wx0 = par.w.x;
    let wy0 = par.w.y;
    let side = par.w.z;
    if (gx < wx0 || gy < wy0 || gx >= wx0 + side || gy >= wy0 + side) { return; }
    let o = (job.a.x * 4096u + u32(ly * 64 + lx)) * 2u;
    let lo = paint[o];
    let hi = paint[o + 1u];
    let px = vec4<f32>(f32(lo & 65535u), f32(lo >> 16u), f32(hi & 65535u), f32(hi >> 16u)) * (1.0 / 32768.0);
    let ci = u32(gy - wy0) * u32(side) + u32(gx - wx0);
    carry[ci] = px;
}
"#;

/// Один отпечаток «小p»: перенос запаса в окне и цвет кисти поверх — точная копия `xiaop_dab`.
const XIAOP_DAB_SHADER: &str = r#"
struct Dab {
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<u32>,
    d: vec4<u32>,
    e: vec4<f32>, // зерно C3: плотность, сила яркости, сила маски плотности, 0
    f: vec4<f32>, // f.x — сила текстуры 1/256
    g: vec4<f32>, // своя краска отпечатка: rgb «premul» + плотность (w < 0 — общая краска пачки)
};
struct Job { a: vec4<u32> }; // slot, tx, ty, 0
struct Par {
    paint: vec4<f32>,
    k: vec4<f32>, // strength, keep, colour, opacity
    w: vec4<i32>, // wx0, wy0, side, dab_index
    f: vec4<u32>, // preserve, 0, 0, 0
    po: vec4<f32>, // узор: центр x, y, период x, период y
    pf: vec4<u32>, // узор: x != 0 — включён
};

@group(0) @binding(0) var<storage, read> dabs: array<Dab>;
@group(0) @binding(1) var<storage, read> jobs: array<Job>;
@group(0) @binding(2) var<storage, read_write> paint: array<u32>;
@group(0) @binding(3) var<storage, read_write> carry: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dirty: array<atomic<u32>>;
@group(0) @binding(5) var stamps: texture_2d_array<u32>;
@group(0) @binding(6) var<uniform> par: Par;
@group(0) @binding(8) var pat_tex: texture_2d<f32>;
@group(0) @binding(9) var pat_smp: sampler;

fn pat_texel(x: f32, y: f32, dims: vec2<f32>) -> vec4<f32> {
    let hx = dims.x * 0.5;
    let hy = dims.y * 0.5;
    if (x < -hx || x >= hx || y < -hy || y >= hy) { return vec4<f32>(0.0); }
    let uv = vec2<f32>(x / dims.x + 0.5, y / dims.y + 0.5);
    return textureSampleLevel(pat_tex, pat_smp, uv, 0.0);
}

fn pattern_at(d: Dab, gx: i32, gy: i32) -> vec4<f32> {
    if (par.pf.x == 0u) { return vec4<f32>(1.0); }
    let dims = vec2<f32>(textureDimensions(pat_tex, 0));
    if (dims.x < 1.0 || dims.y < 1.0) { return vec4<f32>(1.0); }
    let rad = select(d.a.z, d.b.y, d.e.w > 0.0);
    let scale = max(dims.x, dims.y) / max(2.0 * rad, 1.0);
    let x = scale * (f32(gx) + 0.5 - d.a.x);
    let y = scale * (f32(gy) + 0.5 - d.a.y);
    let c = pat_texel(x, y, dims);
    if (c.w <= 0.0001) { return c; }
    let lo_x = -dims.x * 0.5 + 0.5;
    let hi_x = dims.x * 0.5 - 0.5;
    let lo_y = -dims.y * 0.5 + 0.5;
    let hi_y = dims.y * 0.5 - 0.5;
    let cx = clamp(x, lo_x, hi_x);
    let cy = clamp(y, lo_y, hi_y);
    let l = pat_texel(clamp(x - 1.0, lo_x, hi_x), cy, dims);
    let r = pat_texel(clamp(x + 1.0, lo_x, hi_x), cy, dims);
    let u = pat_texel(cx, clamp(y - 1.0, lo_y, hi_y), dims);
    let dn = pat_texel(cx, clamp(y + 1.0, lo_y, hi_y), dims);
    var w = c.w * 4.0;
    var sum = c.rgb * (c.w * 4.0);
    sum = sum + l.rgb * l.w + r.rgb * r.w + u.rgb * u.w + dn.rgb * dn.w;
    w = w + l.w + r.w + u.w + dn.w;
    let inv = 1.0 / max(w, 0.0001);
    return vec4<f32>(sum * inv, c.w);
}

fn tex_at(layer: i32, sw: i32, sh: i32, x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= sw || y >= sh) { return 0.0; }
    return f32(textureLoad(stamps, vec2<i32>(x, y), layer, 0).r);
}
fn sample_stamp(layer: i32, sw: i32, sh: i32, u: f32, v: f32) -> f32 {
    if (sw <= 0 || sh <= 0 || u < -0.5 || v < -0.5 || u >= f32(sw) + 0.5 || v >= f32(sh) + 0.5) { return 0.0; }
    let x = u - 0.5;
    let y = v - 0.5;
    let xf = floor(x);
    let yf = floor(y);
    let x0 = i32(xf);
    let y0 = i32(yf);
    let fx = x - xf;
    let fy = y - yf;
    let top = tex_at(layer, sw, sh, x0, y0) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0) * fx;
    let bottom = tex_at(layer, sw, sh, x0, y0 + 1) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0 + 1) * fx;
    return (top * (1.0 - fy) + bottom * fy) / 255.0;
}
fn profile_at(i: u32) -> f32 {
    let w = max(textureDimensions(stamps, 0).x, 1u);
    return bitcast<f32>(textureLoad(stamps, vec2<i32>(i32(i % w), i32(i / w)), 0, 0).r);
}
fn analytic_coverage(d: Dab, gx: i32, gy: i32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let dist = sqrt(cx * cx + cy * cy);
    let kind = u32(d.e.w);
    if (kind == 1u) {
        let len = i32(d.d.y);
        let u = max(min(dist, d.b.y) - d.a.z, 0.0);
        let t = u * (f32(len - 1) + 0.001) / d.b.x;
        let idx = clamp(i32(t), 0, len - 1);
        return profile_at(d.d.x + u32(idx));
    }
    if (kind == 2u) {
        let f = max(1.0 - max(dist - d.a.z, 0.0) / d.b.x, 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    if (kind == 3u) {
        let f = max(1.0 - dist * (1.0 / d.b.x), 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    return select(0.0, 1.0, dist <= d.b.y);
}
fn coverage(d: Dab, gx: i32, gy: i32, gl: u32) -> f32 {
    if (d.e.w > 0.0) { return analytic_coverage(d, gx, gy); }
    let r = max(d.a.z, 0.01);
    let k = f32(max(d.d.y, d.d.z)) / (2.0 * r);
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let u = (cx * d.a.w + cy * d.b.x) * k + f32(d.d.y) / 2.0;
    let v = (-cx * d.b.x + cy * d.a.w) * k / max(d.b.y, 0.01) + f32(d.d.z) / 2.0;
    let c = sample_stamp(i32(d.d.x), i32(d.d.y), i32(d.d.z), u, v);
    return grain_apply(c, gl, gx & 63, gy & 63, d.e);
}

@compute @workgroup_size(8, 8)
fn dab_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (par.f.y + wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[par.f.y + wg.x];
    let slot = job.a.x;
    let gl = job.a.w;
    let tx = bitcast<i32>(job.a.y);
    let ty = bitcast<i32>(job.a.z);
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let gx = tx * 64 + lx;
    let gy = ty * 64 + ly;
    let d = dabs[par.w.w];
    let o = (slot * 4096u + u32(ly * 64 + lx)) * 2u;
    let lo = paint[o];
    let hi = paint[o + 1u];
    let old_u = vec4<u32>(lo & 65535u, lo >> 16u, hi & 65535u, hi >> 16u);
    let old = vec4<f32>(f32(old_u.x), f32(old_u.y), f32(old_u.z), f32(old_u.w)) / 32768.0;
    var cur_u = old_u;
    var cur = old;
    var changed = false;
    let dx0 = bitcast<i32>(d.c.x);
    let dx1 = bitcast<i32>(d.c.z);
    let dy0 = bitcast<i32>(d.c.y);
    let dy1 = bitcast<i32>(d.c.w);
    let wx0 = par.w.x;
    let wy0 = par.w.y;
    let side = par.w.z;
    let strength = par.k.x;
    let keep = par.k.y;
    let op = par.k.w;
    let ix0 = max(dx0, wx0);
    let ix1 = min(dx1, wx0 + side);
    let iy0 = max(dy0, wy0);
    let iy1 = min(dy1, wy0 + side);
    if (strength > 0.0001 && gx >= ix0 && gx < ix1 && gy >= iy0 && gy < iy1) {
        let cyy = f32(gy) + 0.5 - d.a.y;
        let w2 = d.b.w * d.b.w - cyy * cyy;
        var in_clip = false;
        if (w2 >= 0.0) {
            let ww = sqrt(w2) + 1.0;
            let ra = max(dx0, i32(floor(d.a.x - 0.5 - ww)));
            let rb = min(dx1 - 1, i32(ceil(d.a.x - 0.5 + ww)));
            in_clip = gx >= ra && gx <= rb;
        }
        if (in_clip) {
        let cov = coverage(d, gx, gy, gl) * op;
        let k = clamp(cov * strength, 0.0, 1.0);
        let ci = u32(gy - wy0) * u32(side) + u32(gx - wx0);
        var c = carry[ci];
        var px = old;
        if (k > 0.0) {
            px = old + (c - old) * k;
            var outq = vec4<u32>(
                u32(clamp(px.x, 0.0, 1.0) * 32768.0 + 0.5),
                u32(clamp(px.y, 0.0, 1.0) * 32768.0 + 0.5),
                u32(clamp(px.z, 0.0, 1.0) * 32768.0 + 0.5),
                u32(clamp(px.w, 0.0, 1.0) * 32768.0 + 0.5));
            let a = max(max(outq.x, outq.y), max(outq.z, outq.w));
            outq.w = a;
            if (par.f.x != 0u) {
                let oa = f32(old_u.w);
                let na = max(f32(outq.w), 1.0);
                let rr = clamp(i32(floor(f32(outq.x) * oa / na + 0.5)), 0, i32(old_u.w));
                let gg = clamp(i32(floor(f32(outq.y) * oa / na + 0.5)), 0, i32(old_u.w));
                let bb = clamp(i32(floor(f32(outq.z) * oa / na + 0.5)), 0, i32(old_u.w));
                outq = vec4<u32>(u32(rr), u32(gg), u32(bb), old_u.w);
            }
            if (any(outq != old_u)) {
                paint[o] = outq.x | (outq.y << 16u);
                paint[o + 1u] = outq.z | (outq.w << 16u);
                cur_u = outq;
                cur = vec4<f32>(f32(outq.x), f32(outq.y), f32(outq.z), f32(outq.w)) / 32768.0;
                changed = true;
            }
        }
        if (keep < 1.0) {
            c = c * keep + px * (1.0 - keep);
            carry[ci] = c;
        }
        }
    }
    if (gx >= dx0 && gx < dx1 && gy >= dy0 && gy < dy1) {
        let cov = coverage(d, gx, gy, gl);
        if (cov > 0.0) {
            let a = cov * op * par.k.z;
            if (a > 0.0) {
                let bt = pattern_at(d, gx, gy);
                let src_p = select(par.paint, vec4<f32>(bt.x * bt.w, bt.y * bt.w, bt.z * bt.w, bt.w), par.pf.x != 0u);
                var out = cur + (src_p - cur) * a;
                if (par.f.x != 0u) {
                    let olda = cur.a;
                    var scale = 0.0;
                    if (out.a > 1e-9) { scale = olda / out.a; }
                    out = vec4<f32>(out.rgb * scale, olda);
                }
                let qa = u32(clamp(out.a, 0.0, 1.0) * 32768.0 + 0.5);
                let qr = min(u32(clamp(out.r, 0.0, 1.0) * 32768.0 + 0.5), qa);
                let qg = min(u32(clamp(out.g, 0.0, 1.0) * 32768.0 + 0.5), qa);
                let qb = min(u32(clamp(out.b, 0.0, 1.0) * 32768.0 + 0.5), qa);
                let outq = vec4<u32>(qr, qg, qb, qa);
                if (any(outq != cur_u)) {
                    paint[o] = qr | (qg << 16u);
                    paint[o + 1u] = qb | (qa << 16u);
                    changed = true;
                }
            }
        }
    }
    if (changed) { atomicMax(&dirty[slot], 1u); }
}
"#;

/// Двойная кисть: дописывает в каждый шейдер с `struct Dab` поля второй формы и оборачивает
/// функции покрытия (`coverage`/`coverage_full`/`coverage_legacy`), чтобы основное покрытие
/// умножилось/смешалось со второй формой ровно по формулам PhotoCraft (`dual_blend`).
fn dualize_shader(src: String) -> String {
    if !src.contains("struct Dab {") || src.contains("fn dual_mask_core") {
        return src;
    }
    let mut out = src;
    if let Some(pos) = out.find("struct Dab {") {
        if let Some(rel) = out[pos..].find("\n};").or_else(|| out[pos..].find("};")) {
            let at = pos + rel;
            out.insert_str(at, "\n    h: vec4<f32>,\n    i: vec4<u32>,\n    j: vec4<f32>,\n    k: vec4<f32>,\n");
        }
    }
    let has_full = out.contains("fn coverage_full(");
    let has_legacy = out.contains("fn coverage_legacy(");
    let sig6 = "fn coverage(d: Dab, job: Job, gx: i32, gy: i32, gl: u32, mask_c: f32) -> f32";
    let sig4 = "fn coverage(d: Dab, gx: i32, gy: i32, gl: u32) -> f32";
    let sig3 = "fn coverage(d: Dab, gx: i32, gy: i32) -> f32";
    let kind = if out.contains(sig6) {
        6
    } else if out.contains(sig4) {
        4
    } else if out.contains(sig3) {
        3
    } else {
        0
    };
    out = out.replace("fn coverage_full(", "fn dual_primary_coverage_full(");
    out = out.replace("fn coverage_legacy(", "fn dual_primary_coverage_legacy(");
    out = out.replacen("fn coverage(", "fn dual_primary_coverage(", 1);
    if kind == 0 && !has_full && !has_legacy {
        return out;
    }
    let helpers = r#"
fn dual_hash(v: f32) -> f32 { return fract(sin(v * 12.9898) * 43758.5453); }
// C3 `dualCombineCoverage` (SimpleShaders.metal): режимы 0/1/2/3/4/8/11/17/28.
// t = покрытие второй формы * opacity, d = secondary_strength * flow.
fn dual_sixth(v: f32) -> f32 { let q = v * v; return q * q * q; }
fn dual_height_ref(primary: f32, secondary: f32) -> f32 {
    let a = clamp(primary, 0.0, 1.0);
    let b = clamp(secondary, 0.0, 1.0);
    let middle = 2.0 * (0.5 - abs(a - 0.5));
    let rise = 40.0 * max(0.2 - b, 0.0) * (dual_sixth(a) + dual_sixth(middle));
    return clamp(max(rise + 0.5 * a, (rise - a) * b + 2.0 * a), 0.0, 1.0);
}
fn dual_burn_ref(d: f32, s: f32) -> f32 {
    if (s <= 0.0001) { return 0.0; }
    return min(1.0, 1.0 - (1.0 - d) / s);
}
fn dual_dodge_ref(d: f32, s: f32) -> f32 {
    if (s >= 0.9999) { return 1.0; }
    return min(1.0, d / max(0.0001, 1.0 - s));
}
fn dual_overlay_ref(d: f32, s: f32) -> f32 {
    if (d < 0.5) { return 2.0 * d * s; }
    return 1.0 - 2.0 * (1.0 - d) * (1.0 - s);
}
fn dual_mask_combine(mode: u32, v0: f32, t0: f32, d0: f32) -> f32 {
    let v = clamp(v0, 0.0, 1.0);
    // C3 dualCombineCoverage не требует primary > 0: Normal возвращает s и там,
    // где первая кисть не покрыла; остальные режимы при v = 0 дают 0 по формуле.
    if (d0 <= 0.0) { return v; }
    let s = clamp(t0 * clamp(d0, 0.0, 1.0), 0.0, 1.0);
    var r = v;
    if (mode == 0u) { r = v + (1.0 - v) * s; }
    else if (mode == 1u) { r = v * s; }
    else if (mode == 2u) { r = min(v, s); }
    else if (mode == 3u) { r = dual_burn_ref(v, s); }
    else if (mode == 4u) { r = max(0.0, v + s - 1.0); }
    else if (mode == 8u) { r = dual_dodge_ref(v, s); }
    else if (mode == 11u) { r = dual_overlay_ref(v, s); }
    else if (mode == 17u) { r = select(0.0, 1.0, v + s >= 1.0); }
    else if (mode == 28u) { r = dual_height_ref(v, s); }
    return clamp(r, 0.0, 1.0);
}
fn dual_mask_core(d: Dab, gx: i32, gy: i32, c: f32) -> f32 {
    let pack = d.i.w;
    if ((pack & 1u) == 0u) { return c; }
    let mode = (pack >> 8u) & 255u;
    let cnt = (pack >> 16u) & 255u;
    let p = clamp(c * clamp(d.h.x, 0.0, 1.0), 0.0, 1.5);
    var sec = 0.0;
    let both = (pack & 8u) != 0u;
    for (var n = 0u; n < cnt; n = n + 1u) {
        let fi = f32(n);
        // PhotoCraft DualBuilder: два независимых signed random в [-1,1];
        // both_axes — по X и Y, иначе только поперёк направления мазка.
        let rx = (dual_hash(d.a.x * 0.013 + d.a.y * 0.017 + fi * 3.17 + 1.0) * 2.0 - 1.0) * d.j.y * d.h.z;
        let ry = (dual_hash(d.a.x * 0.021 + d.a.y * 0.029 + fi * 7.31 + 2.0) * 2.0 - 1.0) * d.j.y * d.h.z;
        var ox = rx;
        var oy = ry;
        if (!both) {
            ox = -d.k.y * rx;
            oy = d.k.x * rx;
        }
        let dx = f32(gx) + 0.5 - (d.a.x + ox);
        let dy = f32(gy) + 0.5 - (d.a.y + oy);
        var lx = dx * d.j.z + dy * d.j.w;
        let ly = (-dx * d.j.w + dy * d.j.z) / max(d.j.x, 0.05);
        // Flip в PhotoCraft (legacy dual): каждый отпечаток второй кисти с шансом 50% зеркалится по X.
        if ((pack & 2u) != 0u && (pack & 4u) == 0u) {
            if (dual_hash(d.a.x * 0.031 + d.a.y * 0.037 + fi * 11.17 + 5.0) < 0.5) { lx = -lx; }
        }
        var cov = 0.0;
        if ((pack & 4u) != 0u) {
            let r = max(d.h.z, 0.01);
            let dist = sqrt(lx * lx + ly * ly) / r;
            let hard = clamp(d.h.w, 0.0, 0.99);
            let f = clamp((1.0 - dist) / max(1.0 - hard, 0.01), 0.0, 1.0);
            cov = f * f * (3.0 - 2.0 * f);
        } else {
            let sw = i32(d.i.y);
            let sh = i32(d.i.z);
            let r = max(d.h.z, 0.01);
            let k = f32(max(sw, sh)) / (2.0 * r);
            let u = lx * k + f32(sw) / 2.0;
            let v = ly * k + f32(sh) / 2.0;
            cov = sample_stamp(i32(d.i.x), sw, sh, u, v);
        }
        sec = max(sec, cov);
    }
    let t = clamp(sec * clamp(d.k.w, 0.0, 1.0), 0.0, 1.0);
    let dep = clamp(d.h.y * d.k.z, 0.0, 1.0);
    return dual_mask_combine(mode, p, t, dep);
}
"#;
    out.push_str(helpers);
    if kind == 6 {
        out.push_str("fn coverage(d: Dab, job: Job, gx: i32, gy: i32, gl: u32, mask_c: f32) -> f32 { let c = dual_primary_coverage(d, job, gx, gy, gl, mask_c); return dual_mask_core(d, gx, gy, c); }\n");
    } else if kind == 4 {
        out.push_str("fn coverage(d: Dab, gx: i32, gy: i32, gl: u32) -> f32 { let c = dual_primary_coverage(d, gx, gy, gl); return dual_mask_core(d, gx, gy, c); }\n");
    } else if kind == 3 {
        out.push_str("fn coverage(d: Dab, gx: i32, gy: i32) -> f32 { let c = dual_primary_coverage(d, gx, gy); return dual_mask_core(d, gx, gy, c); }\n");
    }
    if has_full {
        out.push_str("fn coverage_full(d: Dab, job: Job, gx: i32, gy: i32, gl: u32, mask_c: f32) -> f32 { let c = dual_primary_coverage_full(d, job, gx, gy, gl, mask_c); return dual_mask_core(d, gx, gy, c); }\n");
    }
    if has_legacy {
        out.push_str("fn coverage_legacy(d: Dab, gx: i32, gy: i32, gl: u32) -> f32 { let c = dual_primary_coverage_legacy(d, gx, gy, gl); return dual_mask_core(d, gx, gy, c); }\n");
    }
    out
}

/// Заголовок шейдера отпечатка с зерном C3: буфер заранее выпеченного поля (`grain_buf`,
/// биндинг `binding`) и `grain_apply` — точная копия `paint_core::grain::apply_grain`.
/// Одна плитка поля — 64×64 пикселя по два `u32` (`lo = base | dn<<16`, `hi = cell`), Q16.
fn grain_shader(binding: u32, src: &str) -> String {
    format!(
        r#"@group(0) @binding({binding}) var<storage, read> grain_buf: array<u32>;

fn grain_apply(alpha_in: f32, layer: u32, lx: i32, ly: i32, g: vec4<f32>) -> f32 {{
    let density = clamp(g.x, 0.0, 1.0);
    if (density <= 0.0001 || layer == 0xffffffffu) {{ return alpha_in; }}
    let alpha = clamp(alpha_in, 0.0, 1.0);
    let o = (layer * 4096u + u32(ly) * 64u + u32(lx)) * 2u;
    let lo = grain_buf[o];
    let hi = grain_buf[o + 1u];
    let base = f32(lo & 65535u) * (1.0 / 65535.0);
    let dn = f32(lo >> 16u) * (1.0 / 65535.0);
    let cell = f32(hi & 65535u) * (1.0 / 65535.0);
    var noise = base;
    if (g.y > 0.0001) {{ noise = clamp(base + (cell - 0.5) * 1.5 * g.y, 0.0, 1.0); }}
    let over = select(1.0 - 2.0 * (1.0 - alpha) * (1.0 - noise), 2.0 * alpha * noise, alpha < 0.5);
    let blended = alpha + (over - alpha) * density;
    if (g.z <= 0.0001) {{ return clamp(blended, 0.0, 1.0); }}
    let mask = 1.0 - g.z + dn * g.z;
    return clamp(blended * mask, 0.0, 1.0);
}}

"#
    ) + src
}

/// Выпекание поля зерна C3 на видеокарте: одно задание — плитка 64×64 в слой `layer`.
/// Формула 1:1 с `paint_core::grain` (тот же целочисленный хэш, то же квантование Q16).
const GRAIN_BAKE_SHADER: &str = r#"
struct BakeJob { a: vec4<u32> }; // tx, ty (bitcast i32), layer, 0
struct BakePar { p: vec4<f32> }; // noise_scale, warp_amplitude, 0, 0

@group(0) @binding(0) var<storage, read> jobs: array<BakeJob>;
@group(0) @binding(1) var<storage, read_write> out: array<u32>;
@group(0) @binding(2) var<uniform> par: BakePar;

fn gb_hash21(ix: i32, iy: i32) -> f32 {
    var h = u32(ix) * 374761393u ^ u32(iy) * 668265263u;
    h = (h ^ (h >> 13u)) * 1274126177u;
    h = h ^ (h >> 16u);
    return f32(h >> 8u) * (1.0 / 16777216.0);
}
fn gb_lerp(a: f32, b: f32, t: f32) -> f32 { return a + (b - a) * t; }
fn gb_value(px: f32, py: f32) -> f32 {
    let bx = floor(px);
    let by = floor(py);
    let tx = px - bx;
    let ty = py - by;
    let ix = i32(bx);
    let iy = i32(by);
    let sx = tx * tx * (3.0 - 2.0 * tx);
    let sy = ty * ty * (3.0 - 2.0 * ty);
    let n00 = gb_hash21(ix, iy);
    let n10 = gb_hash21(ix + 1, iy);
    let n01 = gb_hash21(ix, iy + 1);
    let n11 = gb_hash21(ix + 1, iy + 1);
    return gb_lerp(gb_lerp(n00, n10, sx), gb_lerp(n01, n11, sx), sy);
}
fn gb_fbm(px: f32, py: f32) -> f32 {
    var amp = 0.56;
    var freq = 1.0;
    var sum = 0.0;
    var norm = 0.0;
    for (var i = 0; i < 3; i = i + 1) {
        sum = sum + gb_value(px * freq, py * freq) * amp;
        norm = norm + amp;
        freq = freq * 2.07;
        amp = amp * 0.5;
    }
    if (norm > 0.0) { return sum / norm; }
    return 0.5;
}
fn gb_noise(gx: i32, gy: i32, scale: f32, warp: f32) -> f32 {
    let r = max(scale, 0.0001);
    let px = f32(gx);
    let py = f32(gy);
    if (warp <= 0.0) { return gb_fbm(px / r, py / r); }
    let wx = (gb_fbm(px * 0.013 + 3.1, py * 0.013 + 7.2) - 0.5) * warp;
    let wy = (gb_fbm(px * 0.013 + 11.3, py * 0.013 + 17.5) - 0.5) * warp;
    return gb_fbm((px + wx) / r, (py + wy) / r);
}
fn gb_cell(gx: i32, gy: i32, scale: f32, warp: f32) -> f32 {
    let r = max(scale, 0.0001);
    let px = f32(gx);
    let py = f32(gy);
    var qx = px / r;
    var qy = py / r;
    if (warp > 0.0) {
        let wx = (gb_fbm(px * 0.013 + 3.1, py * 0.013 + 7.2) - 0.5) * warp;
        let wy = (gb_fbm(px * 0.013 + 11.3, py * 0.013 + 17.5) - 0.5) * warp;
        qx = (px + wx) / r;
        qy = (py + wy) / r;
    }
    return gb_value(qx + 37.0, qy + 53.0);
}
fn gb_q(v: f32) -> u32 { return u32(clamp(v, 0.0, 1.0) * 65535.0 + 0.5); }

@compute @workgroup_size(8, 8)
fn grain_bake_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    if (wg.x >= arrayLength(&jobs)) { return; }
    let job = jobs[wg.x];
    let tx = bitcast<i32>(job.a.x);
    let ty = bitcast<i32>(job.a.y);
    let lx = i32(wg.y) * 8 + i32(lid.x);
    let ly = i32(wg.z) * 8 + i32(lid.y);
    let gx = tx * 64 + lx;
    let gy = ty * 64 + ly;
    let scale = par.p.x;
    let warp = par.p.y;
    let base = gb_noise(gx, gy, scale, warp);
    let dn = gb_noise(gx + 157, gy + 89, scale, warp);
    let cell = gb_cell(gx, gy, scale, warp);
    let o = (job.a.z * 4096u + u32(ly) * 64u + u32(lx)) * 2u;
    out[o] = gb_q(base) | (gb_q(dn) << 16u);
    out[o + 1u] = gb_q(cell);
}
"#;

/// Слоёв выпеченного зерна в буфере: 4096 пикселей × 2 u32 на слой.
const GRAIN_LAYER_WORDS: u64 = 4096 * 2;
const GRAIN_LAYER_BYTES: u64 = GRAIN_LAYER_WORDS * 4;
const GRAIN_INIT_LAYERS: u32 = 64;
const GRAIN_MAX_LAYERS: u32 = 2048;

/// Кэш заранее выпеченного поля зерна на видеокарте: слой буфера на каждую плитку холста.
/// Ключ поля — `(noise_scale, warp_amplitude)`: при смене размера/разброса размера кэш
/// прошлого поля сбрасывается. Внутри одного штриха (и между вызовами с тем же полем)
/// плитки переиспользуются, поэтому шум считается один раз на плитку, а не на отпечаток.
struct GrainBake {
    buf: Arc<wgpu::Buffer>,
    dummy: Arc<wgpu::Buffer>,
    cap: u32,
    next: u32,
    field: Option<(u32, u32)>,
    map: HashMap<Key, u32>,
    pipeline: Option<wgpu::ComputePipeline>,
}

/// Итог подготовки зерна к вызову: буфер (или пустышка) и слой для каждого задания.
struct GrainReady {
    buf: Arc<wgpu::Buffer>,
    layers: Vec<u32>,
}

impl GrainReady {
    #[inline]
    fn layer(&self, i: u32) -> u32 {
        self.layers.get(i as usize).copied().unwrap_or(0xffffffff)
    }
}

impl GrainBake {
    fn alloc(device: &wgpu::Device, cap: u32) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grain_baked"),
            size: cap as u64 * GRAIN_LAYER_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    }

    fn new(device: &wgpu::Device) -> Self {
        let buf = Arc::new(Self::alloc(device, GRAIN_INIT_LAYERS));
        let dummy = Arc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grain_dummy"),
            size: 32,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        GrainBake { buf, dummy, cap: GRAIN_INIT_LAYERS, next: 0, field: None, map: HashMap::new(), pipeline: None }
    }
}

/// Готовит плитки полей зерна («пятно»/«шум»/текстура) к вызову маски и собирает
/// параметры `GD` по каждому отпечатку. Плитки хранятся по 128-битному хэшу содержимого:
/// неизменная плитка не перегружается, изменившаяся получает новый слой.
impl Gpu {
    fn grain_fields_ready(&self, dabs: &[TipDab], jobs: &[MaskJob]) -> GrainFieldsReady {
        let lists: Vec<(Key, Vec<usize>)> = jobs.iter().map(|j| (j.key, j.dabs.clone())).collect();
        self.grain_fields_ready_lists(dabs, &lists)
    }

    fn grain_fields_ready_lists(&self, dabs: &[TipDab], jobs: &[(Key, Vec<usize>)]) -> GrainFieldsReady {
        let mut job_gd: Vec<u8> = Vec::with_capacity(jobs.len() * 64);
        let mut guard = self.grain_fields.lock().unwrap_or_else(|e| e.into_inner());
        let gf = guard.get_or_insert_with(|| GrainFields::new(&self.device));
        let mut job_hashes: Vec<[Option<u128>; 3]> = Vec::with_capacity(jobs.len());
        let mut all_data: HashMap<u128, Arc<[u8]>> = HashMap::new();
        let mut order: Vec<u128> = Vec::new();
        for (job_key, job_dabs) in jobs {
            let mut h = [None, None, None];
            let first = job_dabs.first().copied().unwrap_or(0);
            if let Some(g) = dabs.get(first).and_then(|d| d.gpu_grain.as_ref()) {
                let mut flags = g.flags & 15;
                if g.blot.is_some() {
                    flags |= 16;
                }
                if g.noise.is_some() {
                    flags |= 32;
                }
                if g.tex.is_some() {
                    flags |= 64;
                }
                for v in g.blot_coeff.iter().copied().chain([0.0f32]) {
                    job_gd.extend_from_slice(&v.to_le_bytes());
                }
                for v in g.noise_coeff.iter().copied().chain([0.0f32]) {
                    job_gd.extend_from_slice(&v.to_le_bytes());
                }
                for v in [g.tex_strength as f32, 0.0, 0.0, 0.0] {
                    job_gd.extend_from_slice(&v.to_le_bytes());
                }
                for v in [flags, 0, 0, 0] {
                    job_gd.extend_from_slice(&v.to_le_bytes());
                }
                let patches = [g.blot.as_ref(), g.noise.as_ref(), g.tex.as_ref()];
                for (slot, patch) in patches.iter().enumerate() {
                    if let Some(t) = patch.and_then(|p| field_patch_tile(p, *job_key)) {
                        h[slot] = Some(t.hash);
                        if !all_data.contains_key(&t.hash) {
                            all_data.insert(t.hash, t.data.clone());
                        }
                        if !gf.map.contains_key(&t.hash) && !order.contains(&t.hash) {
                            order.push(t.hash);
                        }
                    }
                }
            } else {
                job_gd.resize(job_gd.len() + 64, 0);
            }
            job_hashes.push(h);
        }
        if !order.is_empty() && gf.next as usize + order.len() > gf.cap as usize {
            let need = gf.next as usize + order.len();
            let mut new_cap = gf.cap;
            while (new_cap as usize) < need && new_cap < FIELD_MAX_LAYERS {
                new_cap = (new_cap * 2).min(FIELD_MAX_LAYERS);
            }
            if (new_cap as usize) >= need {
                let nb = GrainFields::grow(&self.device, &self.queue, &gf.buf, gf.cap, new_cap);
                gf.buf = Arc::new(nb);
                gf.cap = new_cap;
            } else {
                // Кэш переполнен даже на максимуме: освобождаем его и заново грузим
                // все плитки, нужные этому вызову.
                gf.map.clear();
                gf.next = 0;
                order = all_data.keys().copied().collect();
            }
        }
        let mut upload_start: Option<u32> = None;
        let mut upload: Vec<u8> = Vec::new();
        for hash in order {
            if gf.map.contains_key(&hash) {
                continue;
            }
            let Some(data) = all_data.get(&hash) else { continue };
            if data.len() != FIELD_LAYER_BYTES as usize {
                continue;
            }
            let layer = gf.next;
            gf.next += 1;
            if upload_start.is_none() {
                upload_start = Some(layer);
            }
            for c in data.chunks_exact(4) {
                let w = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                upload.extend_from_slice(&w.to_le_bytes());
            }
            gf.map.insert(hash, layer);
        }
        if let Some(st) = upload_start {
            self.queue.write_buffer(&gf.buf, st as u64 * FIELD_LAYER_BYTES, &upload);
        }
        let field_layers: Vec<[u32; 3]> = job_hashes
            .iter()
            .map(|h| {
                h.map(|x| x.and_then(|hash| gf.map.get(&hash).copied()).unwrap_or(0xffff_ffff))
            })
            .collect();
        GrainFieldsReady { buf: gf.buf.clone(), gd: job_gd, field_layers }
    }
}

/// Готовит выпеченное поле зерна для вызова отпечатков: досчитывает недостающие плитки
/// (одним compute-проходом, до dispatch отпечатков — очередь гарантирует порядок) и
/// возвращает слой для каждого задания (`keys` — ключи плиток заданий по порядку).
impl Gpu {
    fn grain_ready(&self, dabs: &[TipDab], keys: &[Key]) -> GrainReady {
        let mut guard = self.grain.lock().unwrap_or_else(|e| e.into_inner());
        let gb = guard.get_or_insert_with(|| GrainBake::new(&self.device));
        let first = dabs.iter().find_map(|d| d.grain.filter(|g| g.active()));
        let Some(r) = first else {
            return GrainReady { buf: gb.dummy.clone(), layers: Vec::new() };
        };
        let field = r.field_key();
        if gb.field != Some(field) {
            gb.field = Some(field);
            gb.map.clear();
            gb.next = 0;
        }
        let mut layers = Vec::with_capacity(keys.len());
        let mut new_jobs: Vec<(i32, i32, u32)> = Vec::new();
        for &key in keys {
            if let Some(&layer) = gb.map.get(&key) {
                layers.push(layer);
                continue;
            }
            if gb.next >= gb.cap {
                if gb.cap < GRAIN_MAX_LAYERS {
                    let new_cap = (gb.cap * 2).min(GRAIN_MAX_LAYERS);
                    let nb = Self::grain_grow(&self.device, &self.queue, &gb.buf, gb.cap, new_cap);
                    gb.buf = Arc::new(nb);
                    gb.cap = new_cap;
                } else {
                    gb.map.clear();
                    gb.next = 0;
                }
            }
            let layer = gb.next;
            gb.next += 1;
            gb.map.insert(key, layer);
            new_jobs.push((key.0, key.1, layer));
            layers.push(layer);
        }
        if !new_jobs.is_empty() {
            let n_jobs = new_jobs.len() as u32;
            let mut jb = Vec::with_capacity(new_jobs.len() * 16);
            for (tx, ty, layer) in new_jobs {
                for v in [tx as u32, ty as u32, layer, 0u32] {
                    jb.extend_from_slice(&v.to_le_bytes());
                }
            }
            let jobs = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("grain_bake_jobs"),
                size: jb.len() as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&jobs, 0, &jb);
            let mut pb = Vec::with_capacity(16);
            for v in [r.noise_scale, r.warp_amplitude, 0.0f32, 0.0f32] {
                pb.extend_from_slice(&v.to_le_bytes());
            }
            let par = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("grain_bake_par"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&par, 0, &pb);
            if gb.pipeline.is_none() {
                gb.pipeline = Some(make_pipeline(
                    &self.device,
                    "gpu_tip_grain_bake",
                    GRAIN_BAKE_SHADER,
                    "grain_bake_main",
                    &[storage(0, true), storage(1, false), uniform_entry(2)],
                ));
            }
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_grain_bake"),
                layout: &gb.pipeline.as_ref().unwrap().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: jobs.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: gb.buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: par.as_entire_binding() },
                ],
            });
            let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("grain_bake") });
            {
                let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("grain_bake"), timestamp_writes: None });
                cp.set_pipeline(gb.pipeline.as_ref().unwrap());
                cp.set_bind_group(0, &bind, &[]);
                cp.dispatch_workgroups(n_jobs, 8, 8);
            }
            self.queue.submit(Some(enc.finish()));
        }
        GrainReady { buf: gb.buf.clone(), layers }
    }

    /// Увеличить буфер выпеченного зерна, перенеся уже выпеченные слои.
    fn grain_grow(device: &wgpu::Device, queue: &wgpu::Queue, old: &wgpu::Buffer, old_cap: u32, new_cap: u32) -> wgpu::Buffer {
        let nb = GrainBake::alloc(device, new_cap);
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("grain_grow") });
        enc.copy_buffer_to_buffer(old, 0, &nb, 0, old_cap as u64 * GRAIN_LAYER_BYTES);
        queue.submit(Some(enc.finish()));
        nb
    }
}

/// Слой буфера полей зерна: плитка 64×64 байт, упакованная по 4 байта в u32 = 1024 слова.
const FIELD_LAYER_WORDS: u64 = 1024;
const FIELD_LAYER_BYTES: u64 = FIELD_LAYER_WORDS * 4;
const FIELD_INIT_LAYERS: u32 = 64;
const FIELD_MAX_LAYERS: u32 = 2048;

/// Кэш плиток полей «пятна»/«шума»/текстуры в видеопамяти.
/// Ключ — 128-битный хэш содержимого плитки: одинаковая плитка (в том числе из разных
/// кистей/штрихов) грузится один раз; изменилось содержимое — меняется хэш и слой.
struct GrainFields {
    buf: Arc<wgpu::Buffer>,
    cap: u32,
    next: u32,
    map: HashMap<u128, u32>,
}

impl GrainFields {
    fn alloc(device: &wgpu::Device, cap: u32) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grain_fields"),
            size: cap as u64 * FIELD_LAYER_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    }

    fn new(device: &wgpu::Device) -> Self {
        let buf = Arc::new(Self::alloc(device, FIELD_INIT_LAYERS));
        GrainFields { buf, cap: FIELD_INIT_LAYERS, next: 0, map: HashMap::new() }
    }

    fn grow(device: &wgpu::Device, queue: &wgpu::Queue, old: &wgpu::Buffer, old_cap: u32, new_cap: u32) -> wgpu::Buffer {
        let nb = Self::alloc(device, new_cap);
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("grain_fields_grow") });
        enc.copy_buffer_to_buffer(old, 0, &nb, 0, old_cap as u64 * FIELD_LAYER_BYTES);
        queue.submit(Some(enc.finish()));
        nb
    }
}

/// Плитка поля для ключа холста `key` из прямоугольника `p`.
fn field_patch_tile<'a>(p: &'a paint_core::tip_gpu::GrainPatchGpu, key: Key) -> Option<&'a paint_core::tip_gpu::GrainTileGpu> {
    let tx = key.0 - p.tx0;
    let ty = key.1 - p.ty0;
    if tx < 0 || ty < 0 || tx >= p.nx || ty >= p.ny {
        return None;
    }
    p.tiles.get((ty * p.nx + tx) as usize)
}

/// Итог подготовки полей зерна: буфер плиток, параметры `GD` по заданиям и слои плиток.
struct GrainFieldsReady {
    buf: Arc<wgpu::Buffer>,
    gd: Vec<u8>,
    field_layers: Vec<[u32; 3]>,
}

/// Кэш текстуры-атласа штампов для одного набора отпечатков.
struct StampCache {
    stamp: Arc<Stamp>,
    texture: Arc<wgpu::Texture>,
    view: Arc<wgpu::TextureView>,
}

/// Плитки, живущие в видеопамяти во время штриха: один большой буфер-«сляб», место
/// каждой плитки в нём (`slots`) и список изменённых с последней выгрузки (`dirty`).
struct Resident {
    slab: wgpu::Buffer,
    cap: u32,
    slots: HashMap<Key, u32>,
    next: u32,
    dirty: Vec<Key>,
    dirty_set: std::collections::HashSet<Key>,
}

/// Видеопамять смешивающего штриха: четыре сляба на одни и те же слоты плиток —
/// чистая краска (`paint`), основа до штриха (`base`), показываемое состояние (`view`)
/// и карта покрытия (`cov`, одно u32 на точку), плюс таблица `pooled_over` для шейдера края.
/// Цепочка одиночных отпечатков (щетина/мелкая пачка, где смеситель кладёт по 1 отпечатку
/// за шаг): один рабочий блок последовательно проходит все отпечатки, для каждого сам
/// выбирает средний цвет, обновляет `mix_state` и кладёт краску — без сотен залпов GPU на точку.
const FUSED_MIX_SHADER: &str = r#"
struct Dab {
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<u32>,
    d: vec4<u32>,
    e: vec4<f32>,
    f: vec4<f32>,
    g: vec4<f32>,
};
struct FusedPar {
    brush: vec4<f32>,
    batch_count: u32,
    preserve: u32,
    tile_count: u32,
    pad: u32,
    po: vec4<f32>,
    pf: vec4<u32>,
};
struct Cur {
    idx: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
};
@group(0) @binding(0) var<storage, read> dabs: array<Dab>;
@group(0) @binding(1) var<storage, read_write> pixels: array<u32>;
@group(0) @binding(2) var<storage, read_write> state: array<f32>;
@group(0) @binding(3) var<storage, read_write> hits: array<atomic<u32>>;
@group(0) @binding(4) var<storage, read> tiles: array<vec4<u32>>;
@group(0) @binding(5) var<uniform> par: FusedPar;
@group(0) @binding(6) var stamps: texture_2d_array<u32>;
@group(0) @binding(7) var<uniform> cur: Cur;
@group(0) @binding(8) var<storage, read> batches: array<vec4<u32>>;
@group(0) @binding(9) var<storage, read> stages: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> sums: array<atomic<u32>>;
@group(0) @binding(11) var pat_tex: texture_2d<f32>;
@group(0) @binding(12) var pat_smp: sampler;

fn pat_texel(x: f32, y: f32, dims: vec2<f32>) -> vec4<f32> {
    let hx = dims.x * 0.5;
    let hy = dims.y * 0.5;
    if (x < -hx || x >= hx || y < -hy || y >= hy) { return vec4<f32>(0.0); }
    let uv = vec2<f32>(x / dims.x + 0.5, y / dims.y + 0.5);
    return textureSampleLevel(pat_tex, pat_smp, uv, 0.0);
}

fn pattern_at(d: Dab, gx: i32, gy: i32) -> vec4<f32> {
    if (par.pf.x == 0u) { return vec4<f32>(1.0); }
    let dims = vec2<f32>(textureDimensions(pat_tex, 0));
    if (dims.x < 1.0 || dims.y < 1.0) { return vec4<f32>(1.0); }
    let rad = select(d.a.z, d.b.y, d.e.w > 0.0);
    let scale = max(dims.x, dims.y) / max(2.0 * rad, 1.0);
    let x = scale * (f32(gx) + 0.5 - d.a.x);
    let y = scale * (f32(gy) + 0.5 - d.a.y);
    let c = pat_texel(x, y, dims);
    if (c.w <= 0.0001) { return c; }
    let lo_x = -dims.x * 0.5 + 0.5;
    let hi_x = dims.x * 0.5 - 0.5;
    let lo_y = -dims.y * 0.5 + 0.5;
    let hi_y = dims.y * 0.5 - 0.5;
    let cx = clamp(x, lo_x, hi_x);
    let cy = clamp(y, lo_y, hi_y);
    let l = pat_texel(clamp(x - 1.0, lo_x, hi_x), cy, dims);
    let r = pat_texel(clamp(x + 1.0, lo_x, hi_x), cy, dims);
    let u = pat_texel(cx, clamp(y - 1.0, lo_y, hi_y), dims);
    let dn = pat_texel(cx, clamp(y + 1.0, lo_y, hi_y), dims);
    var w = c.w * 4.0;
    var sum = c.rgb * (c.w * 4.0);
    sum = sum + l.rgb * l.w + r.rgb * r.w + u.rgb * u.w + dn.rgb * dn.w;
    w = w + l.w + r.w + u.w + dn.w;
    let inv = 1.0 / max(w, 0.0001);
    return vec4<f32>(sum * inv, c.w);
}

var<workgroup> red: array<atomic<u32>, 5>;
var<workgroup> wrote: atomic<u32>;

fn tex_at(layer: i32, sw: i32, sh: i32, x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= sw || y >= sh) { return 0.0; }
    return f32(textureLoad(stamps, vec2<i32>(x, y), layer, 0).r);
}
fn sample_stamp(layer: i32, sw: i32, sh: i32, u: f32, v: f32) -> f32 {
    if (sw <= 0 || sh <= 0 || u < -0.5 || v < -0.5 || u >= f32(sw) + 0.5 || v >= f32(sh) + 0.5) { return 0.0; }
    let x = u - 0.5;
    let y = v - 0.5;
    let xf = floor(x);
    let yf = floor(y);
    let x0 = i32(xf);
    let y0 = i32(yf);
    let fx = x - xf;
    let fy = y - yf;
    let top = tex_at(layer, sw, sh, x0, y0) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0) * fx;
    let bottom = tex_at(layer, sw, sh, x0, y0 + 1) * (1.0 - fx) + tex_at(layer, sw, sh, x0 + 1, y0 + 1) * fx;
    return (top * (1.0 - fy) + bottom * fy) / 255.0;
}
fn profile_at(i: u32) -> f32 {
    let w = max(textureDimensions(stamps, 0).x, 1u);
    return bitcast<f32>(textureLoad(stamps, vec2<i32>(i32(i % w), i32(i / w)), 0, 0).r);
}
fn analytic_coverage(d: Dab, gx: i32, gy: i32) -> f32 {
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let dist = sqrt(cx * cx + cy * cy);
    let kind = u32(d.e.w);
    if (kind == 1u) {
        let len = i32(d.d.y);
        let u = max(min(dist, d.b.y) - d.a.z, 0.0);
        let t = u * (f32(len - 1) + 0.001) / d.b.x;
        let idx = clamp(i32(t), 0, len - 1);
        return profile_at(d.d.x + u32(idx));
    }
    if (kind == 2u) {
        let f = max(1.0 - max(dist - d.a.z, 0.0) / d.b.x, 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    if (kind == 3u) {
        let f = max(1.0 - dist * (1.0 / d.b.x), 0.0);
        return (f * f * f - f) * d.b.w + f;
    }
    return select(0.0, 1.0, dist <= d.b.y);
}
fn coverage(d: Dab, gx: i32, gy: i32) -> f32 {
    if (d.e.w > 0.0) { return analytic_coverage(d, gx, gy); }
    let r = max(d.a.z, 0.01);
    let k = f32(max(d.d.y, d.d.z)) / (2.0 * r);
    let cx = f32(gx) + 0.5 - d.a.x;
    let cy = f32(gy) + 0.5 - d.a.y;
    let u = (cx * d.a.w + cy * d.b.x) * k + f32(d.d.y) / 2.0;
    let v = (-cx * d.b.x + cy * d.a.w) * k / max(d.b.y, 0.01) + f32(d.d.z) / 2.0;
    return sample_stamp(i32(d.d.x), i32(d.d.y), i32(d.d.z), u, v);
}

// Блок 16x16 пикселей одной плитки (сетка: wg.x = плитка * 16 + блок 4x4).
// Каждый поток — один пиксель; сумма блока уходит в `sums[пачка]` одним набором атомиков.
@compute @workgroup_size(16, 16)
fn sample_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let li = u32(lid.y) * 16u + u32(lid.x);
    if (li < 5u) { atomicStore(&red[li], 0u); }
    workgroupBarrier();
    let wi = wg.x >> 4u;
    let bi = cur.idx;
    if (wi < par.tile_count && bi < par.batch_count) {
        let bt = batches[bi];
        let bs = bt.x;
        let bn = bt.y;
        let blk = wg.x & 15u;
        let col = (blk & 3u) * 16u + lid.x;
        let row = (blk >> 2u) * 16u + lid.y;
        let e = tiles[wi];
        let gx = i32(e.x & 65535u) * 64 + i32(col);
        let gy = i32(e.x >> 16u) * 64 + i32(row);
        var covered = false;
        for (var k = 0u; k < bn; k = k + 1u) {
            let d = dabs[bs + k];
            if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) {
                continue;
            }
            if (coverage(d, gx, gy) > 0.0) {
                covered = true;
                break;
            }
        }
        if (covered) {
            let p = row * 64u + col;
            let o = (e.y * 4096u + p) * 2u;
            let lo = pixels[o];
            let hi = pixels[o + 1u];
            atomicAdd(&red[0], lo & 65535u);
            atomicAdd(&red[1], lo >> 16u);
            atomicAdd(&red[2], hi & 65535u);
            atomicAdd(&red[3], hi >> 16u);
            atomicAdd(&red[4], 1u);
        }
    }
    workgroupBarrier();
    if (li == 0u && wi < par.tile_count && bi < par.batch_count) {
        if (atomicLoad(&red[4]) != 0u) {
            let base = bi * 8u;
            atomicAdd(&sums[base + 0u], atomicLoad(&red[0]));
            atomicAdd(&sums[base + 1u], atomicLoad(&red[1]));
            atomicAdd(&sums[base + 2u], atomicLoad(&red[2]));
            atomicAdd(&sums[base + 3u], atomicLoad(&red[3]));
            atomicAdd(&sums[base + 4u], atomicLoad(&red[4]));
        }
    }
}

// Один поток: по общей сумме пачки обновляет цвет смесителя (как MIX_SHADER).
@compute @workgroup_size(1)
fn mix_update() {
    let bi = cur.idx;
    if (bi >= par.batch_count) { return; }
    let base = bi * 8u;
    let st = stages[bi];
    let sum = vec4<f32>(
        f32(atomicLoad(&sums[base + 0u])),
        f32(atomicLoad(&sums[base + 1u])),
        f32(atomicLoad(&sums[base + 2u])),
        f32(atomicLoad(&sums[base + 3u]))) * (1.0 / 32768.0);
    let count = f32(atomicLoad(&sums[base + 4u]));
    let cnt = max(count, 1.0);
    let premul = sum / cnt;
    let alpha = premul.w;
    var straight = vec3<f32>(par.brush.x, par.brush.y, par.brush.z);
    if (count > 0.0 && alpha >= 1.0 / 128.0) {
        straight = premul.xyz / alpha;
    }
    let a = alpha + (1.0 - alpha) * st.y;
    let c = premul.xyz + (straight - premul.xyz) * st.y;
    var out = vec4<f32>(c + (a * par.brush.xyz - c) * st.x, a);
    if (state[4] > 0.5) {
        let last = vec4<f32>(state[0], state[1], state[2], state[3]);
        out = last + (out - last) * st.z;
    }
    state[0] = out.x;
    state[1] = out.y;
    state[2] = out.z;
    state[3] = out.w;
    state[4] = 1.0;
}

// Блок 16x16 пикселей одной плитки: каждый поток кладёт все отпечатки пачки по очереди
// в свой пиксель, поэтому порядок отпечатков сохраняется без гонок.
@compute @workgroup_size(16, 16)
fn lay_main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
    let li = u32(lid.y) * 16u + u32(lid.x);
    if (li == 0u) { atomicStore(&wrote, 0u); }
    workgroupBarrier();
    let wi = wg.x >> 4u;
    let bi = cur.idx;
    if (wi < par.tile_count && bi < par.batch_count) {
        let bt = batches[bi];
        let bs = bt.x;
        let bn = bt.y;
        if (bn != 0u) {
            let blk = wg.x & 15u;
            let col = (blk & 3u) * 16u + lid.x;
            let row = (blk >> 2u) * 16u + lid.y;
            let e = tiles[wi];
            let gx = i32(e.x & 65535u) * 64 + i32(col);
            let gy = i32(e.x >> 16u) * 64 + i32(row);
            let p = row * 64u + col;
            let o = (e.y * 4096u + p) * 2u;
            let lo0 = pixels[o];
            let hi0 = pixels[o + 1u];
            var px = vec4<f32>(
                f32(lo0 & 65535u), f32(lo0 >> 16u),
                f32(hi0 & 65535u), f32(hi0 >> 16u)) / 32768.0;
            let pc = vec4<f32>(state[0], state[1], state[2], state[3]);
            let has_pat = par.pf.x != 0u;
            var qa = u32(clamp(px.a, 0.0, 1.0) * 32768.0 + 0.5);
            var qr = min(u32(clamp(px.r, 0.0, 1.0) * 32768.0 + 0.5), qa);
            var qg = min(u32(clamp(px.g, 0.0, 1.0) * 32768.0 + 0.5), qa);
            var qb = min(u32(clamp(px.b, 0.0, 1.0) * 32768.0 + 0.5), qa);
            var changed = false;
            for (var k = 0u; k < bn; k = k + 1u) {
                let d = dabs[bs + k];
                if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) {
                    continue;
                }
                let c = coverage(d, gx, gy);
                if (c <= 0.0) { continue; }
                let a = c * clamp(d.b.z, 0.0, 1.0);
                if (a <= 0.0) { continue; }
                let base = select(pc, d.g, d.g.w >= 0.0);
                var src = base;
                if (has_pat) {
                    let pt = pattern_at(d, gx, gy);
                    src = vec4<f32>(pt.xyz * pt.w * base.w, pt.w * base.w);
                }
                var out = px + (src - px) * a;
                if (par.preserve != 0u) {
                    let olda = px.a;
                    var scale = 0.0;
                    if (out.a > 1e-9) { scale = olda / out.a; }
                    out = vec4<f32>(out.rgb * scale, olda);
                }
                qa = u32(clamp(out.a, 0.0, 1.0) * 32768.0 + 0.5);
                qr = min(u32(clamp(out.r, 0.0, 1.0) * 32768.0 + 0.5), qa);
                qg = min(u32(clamp(out.g, 0.0, 1.0) * 32768.0 + 0.5), qa);
                qb = min(u32(clamp(out.b, 0.0, 1.0) * 32768.0 + 0.5), qa);
                px = vec4<f32>(f32(qr), f32(qg), f32(qb), f32(qa)) / 32768.0;
                changed = true;
            }
            if (changed) {
                pixels[o] = qr | (qg << 16u);
                pixels[o + 1u] = qb | (qa << 16u);
                atomicStore(&wrote, 1u);
            }
        }
    }
    workgroupBarrier();
    if (li == 0u && wi < par.tile_count && atomicLoad(&wrote) != 0u) {
        atomicMax(&hits[tiles[wi].z], 1u);
    }
}

// Один рабочий блок на весь вызов, когда плиток мало: все пачки идут подряд
// в одном диспетче, с общей памятью для сумм и состояния смесителя.
var<workgroup> wsum: array<atomic<u32>, 5>;
var<workgroup> wstate: array<f32, 5>;
var<workgroup> wwrote: atomic<u32>;

@compute @workgroup_size(16, 16)
fn seq_main(@builtin(local_invocation_id) lid: vec3<u32>) {
    let li = u32(lid.y) * 16u + u32(lid.x);
    if (li == 0u) {
        wstate[0] = state[0];
        wstate[1] = state[1];
        wstate[2] = state[2];
        wstate[3] = state[3];
        wstate[4] = state[4];
    }
    workgroupBarrier();
    let total = par.tile_count * 4096u;
    for (var bi = 0u; bi < par.batch_count; bi = bi + 1u) {
        if (li < 5u) { atomicStore(&wsum[li], 0u); }
        if (li == 0u) { atomicStore(&wwrote, 0u); }
        workgroupBarrier();
        let bt = batches[bi];
        let bs = bt.x;
        let bn = bt.y;
        var s0 = 0u;
        var s1 = 0u;
        var s2 = 0u;
        var s3 = 0u;
        var sc = 0u;
        for (var pi = li; pi < total; pi = pi + 256u) {
            let wi = pi / 4096u;
            let p = pi % 4096u;
            let col = p % 64u;
            let row = p / 64u;
            let e = tiles[wi];
            let gx = i32(e.x & 65535u) * 64 + i32(col);
            let gy = i32(e.x >> 16u) * 64 + i32(row);
            var covered = false;
            for (var k = 0u; k < bn; k = k + 1u) {
                let d = dabs[bs + k];
                if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) {
                    continue;
                }
                if (coverage(d, gx, gy) > 0.0) {
                    covered = true;
                    break;
                }
            }
            if (covered) {
                let o = (e.y * 4096u + p) * 2u;
                let lo = pixels[o];
                let hi = pixels[o + 1u];
                s0 = s0 + (lo & 65535u);
                s1 = s1 + (lo >> 16u);
                s2 = s2 + (hi & 65535u);
                s3 = s3 + (hi >> 16u);
                sc = sc + 1u;
            }
        }
        if (sc != 0u) {
            atomicAdd(&wsum[0], s0);
            atomicAdd(&wsum[1], s1);
            atomicAdd(&wsum[2], s2);
            atomicAdd(&wsum[3], s3);
            atomicAdd(&wsum[4], sc);
        }
        workgroupBarrier();
        if (li == 0u) {
            let st = stages[bi];
            let sum = vec4<f32>(
                f32(atomicLoad(&wsum[0])),
                f32(atomicLoad(&wsum[1])),
                f32(atomicLoad(&wsum[2])),
                f32(atomicLoad(&wsum[3]))) * (1.0 / 32768.0);
            let count = f32(atomicLoad(&wsum[4]));
            let cnt = max(count, 1.0);
            let premul = sum / cnt;
            let alpha = premul.w;
            var straight = vec3<f32>(par.brush.x, par.brush.y, par.brush.z);
            if (count > 0.0 && alpha >= 1.0 / 128.0) {
                straight = premul.xyz / alpha;
            }
            let a = alpha + (1.0 - alpha) * st.y;
            let c = premul.xyz + (straight - premul.xyz) * st.y;
            var out = vec4<f32>(c + (a * par.brush.xyz - c) * st.x, a);
            if (wstate[4] > 0.5) {
                let last = vec4<f32>(wstate[0], wstate[1], wstate[2], wstate[3]);
                out = last + (out - last) * st.z;
            }
            wstate[0] = out.x;
            wstate[1] = out.y;
            wstate[2] = out.z;
            wstate[3] = out.w;
            wstate[4] = 1.0;
        }
        workgroupBarrier();
        let pc = vec4<f32>(wstate[0], wstate[1], wstate[2], wstate[3]);
        var hmask = 0u;
        if (bn != 0u) {
            for (var pi = li; pi < total; pi = pi + 256u) {
                let wi = pi / 4096u;
                let p = pi % 4096u;
                let col = p % 64u;
                let row = p / 64u;
                let e = tiles[wi];
                let gx = i32(e.x & 65535u) * 64 + i32(col);
                let gy = i32(e.x >> 16u) * 64 + i32(row);
                let has_pat = par.pf.x != 0u;
                let o = (e.y * 4096u + p) * 2u;
                let lo0 = pixels[o];
                let hi0 = pixels[o + 1u];
                var px = vec4<f32>(
                    f32(lo0 & 65535u), f32(lo0 >> 16u),
                    f32(hi0 & 65535u), f32(hi0 >> 16u)) / 32768.0;
                var qa = u32(clamp(px.a, 0.0, 1.0) * 32768.0 + 0.5);
                var qr = min(u32(clamp(px.r, 0.0, 1.0) * 32768.0 + 0.5), qa);
                var qg = min(u32(clamp(px.g, 0.0, 1.0) * 32768.0 + 0.5), qa);
                var qb = min(u32(clamp(px.b, 0.0, 1.0) * 32768.0 + 0.5), qa);
                var changed = false;
                for (var k = 0u; k < bn; k = k + 1u) {
                    let d = dabs[bs + k];
                    if (gx < bitcast<i32>(d.c.x) || gx > bitcast<i32>(d.c.z) || gy < bitcast<i32>(d.c.y) || gy > bitcast<i32>(d.c.w)) {
                        continue;
                    }
                    let c = coverage(d, gx, gy);
                    if (c <= 0.0) { continue; }
                    let a = c * clamp(d.b.z, 0.0, 1.0);
                    if (a <= 0.0) { continue; }
                    let base = select(pc, d.g, d.g.w >= 0.0);
                    var src = base;
                    if (has_pat) {
                        let pt = pattern_at(d, gx, gy);
                        src = vec4<f32>(pt.xyz * pt.w * base.w, pt.w * base.w);
                    }
                    var out = px + (src - px) * a;
                    if (par.preserve != 0u) {
                        let olda = px.a;
                        var scale = 0.0;
                        if (out.a > 1e-9) { scale = olda / out.a; }
                        out = vec4<f32>(out.rgb * scale, olda);
                    }
                    qa = u32(clamp(out.a, 0.0, 1.0) * 32768.0 + 0.5);
                    qr = min(u32(clamp(out.r, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    qg = min(u32(clamp(out.g, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    qb = min(u32(clamp(out.b, 0.0, 1.0) * 32768.0 + 0.5), qa);
                    px = vec4<f32>(f32(qr), f32(qg), f32(qb), f32(qa)) / 32768.0;
                    changed = true;
                }
                if (changed) {
                    pixels[o] = qr | (qg << 16u);
                    pixels[o + 1u] = qb | (qa << 16u);
                    hmask = hmask | (1u << wi);
                }
            }
        }
        if (hmask != 0u) { atomicOr(&wwrote, hmask); }
        workgroupBarrier();
        if (li == 0u) {
            let m = atomicLoad(&wwrote);
            if (m != 0u) {
                for (var wi = 0u; wi < par.tile_count; wi = wi + 1u) {
                    if ((m & (1u << wi)) != 0u) {
                        atomicMax(&hits[tiles[wi].z], 1u);
                    }
                }
            }
            state[0] = wstate[0];
            state[1] = wstate[1];
            state[2] = wstate[2];
            state[3] = wstate[3];
            state[4] = wstate[4];
        }
    }
}

"#;

const MIX_SHADER: &str = r#"
struct MixPar {
    n: f32,
    blend: f32,
    dilution: f32,
    keep: f32,
    brush: vec4<f32>,
    njobs: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
};
@group(0) @binding(0) var<storage, read> sums: array<u32>;
@group(0) @binding(1) var<storage, read_write> state: array<f32>;
@group(0) @binding(2) var<uniform> par: MixPar;

@compute @workgroup_size(1)
fn mix_main() {
    var sum = vec4<f32>(0.0);
    var count: f32 = 0.0;
    for (var j = 0u; j < par.njobs; j = j + 1u) {
        sum += vec4<f32>(f32(sums[j * 8u]), f32(sums[j * 8u + 1u]), f32(sums[j * 8u + 2u]), f32(sums[j * 8u + 3u])) * (1.0 / 32768.0);
        count += f32(sums[j * 8u + 4u]);
    }
    let cnt = max(count, 1.0);
    let premul = sum / cnt;
    let alpha = premul.w;
    var straight = vec3<f32>(par.brush.x, par.brush.y, par.brush.z);
    if (count > 0.0 && alpha >= 1.0 / 128.0) {
        straight = premul.xyz / alpha;
    }
    let a = alpha + (1.0 - alpha) * par.dilution;
    let c = premul.xyz + (straight - premul.xyz) * par.dilution;
    var out = vec4<f32>(c + (a * par.brush.xyz - c) * par.blend, a);
    if (state[4] > 0.5) {
        let last = vec4<f32>(state[0], state[1], state[2], state[3]);
        out = last + (out - last) * par.keep;
    }
    state[0] = out.x;
    state[1] = out.y;
    state[2] = out.z;
    state[3] = out.w;
    state[4] = 1.0;
}
"#;

fn chain_lay_shader() -> &'static str {
    static S: OnceLock<String> = OnceLock::new();
    S.get_or_init(|| {
        let s = dualize_shader(
            grain_shader(10, LAY_SHADER).replacen(
                "@group(0) @binding(8) var stamp_sampler: sampler;",
                "@group(0) @binding(8) var stamp_sampler: sampler;\n@group(0) @binding(9) var<storage, read> dyn_paint: array<f32>;",
                1,
            )
            .replace(
                "let base_src = select(par.paint, d.g, d.g.w >= 0.0);",
                "let pc = vec4<f32>(dyn_paint[0], dyn_paint[1], dyn_paint[2], dyn_paint[3]);\n        let base_src = select(pc, d.g, d.g.w >= 0.0);",
            ),
        );
        s
    })
}

struct Vram {    cap: u32,
    paint: wgpu::Buffer,
    base: wgpu::Buffer,
    view: wgpu::Buffer,
    /// Показ для копирования в атлас лежит в `paint` (смешивающий живой штрих без влажного края),
    /// а не в `view`.
    preview_is_paint: bool,
    cov_cap: u32,
    cov: wgpu::Buffer,
    pooled: wgpu::Buffer,
    slots: HashMap<Key, u32>,
    /// Обратная таблица слотов: `slot_keys[slot]` — ключ плитки.
    slot_keys: Vec<Key>,
    next: u32,
    cov_slots: HashMap<Key, u32>,
    cov_next: u32,
    mix_state: wgpu::Buffer,
    pending: Vec<VramPending>,
    last_paint: Option<[f64; 4]>,
    flush_read: Option<(wgpu::Buffer, u64)>,
    hits_read: Option<(wgpu::Buffer, u64)>,
    /// Две сетки размытия (a → b → a) и их ёмкость в клетках.
    blur_scratch: Option<(wgpu::Buffer, wgpu::Buffer, u32)>,
    /// Запас окна «小p» (vec4<f32> на клетку) и его ёмкость в клетках.
    xiaop_carry: Option<(wgpu::Buffer, u32)>,
}

impl Gpu {
    /// Текстура узора для привязки: пока узора нет — белый пиксель 1×1.
    fn ensure_pattern_view(&self, g: &mut PatternGpu) {
        if g.sampler.is_none() {
            g.sampler = Some(self.device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("gpu_tip_pattern_sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }));
        }
        if g.view.is_some() {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_tip_pattern_white"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::ImageCopyTexture { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &[255u8; 4],
            wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        g.view = Some(tex.create_view(&wgpu::TextureViewDescriptor::default()));
        g.tex = Some(tex);
    }

    /// Захват узора для бинд-группы: страж (текстура/сэмплер), `[cx, cy, px, py]`, флаг включения.
    fn pattern_lock(&self) -> (std::sync::MutexGuard<'_, PatternGpu>, [f32; 4], [u32; 4]) {
        let mut g = self.pattern.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_pattern_view(&mut g);
        let po = g.po;
        let pf = [g.on, 0, 0, 0];
        (g, po, pf)
    }

    /// Дописать в uniform-буфер узора `po` и `pf` (по 16 байт).
    fn push_pattern_uniform(par: &mut Vec<u8>, po: [f32; 4], pf: [u32; 4]) {
        for f in po {
            par.extend_from_slice(&f.to_le_bytes());
        }
        for x in pf {
            par.extend_from_slice(&x.to_le_bytes());
        }
    }

    /// Постоянный буфер чтения (MAP_READ): создаётся один раз и переиспользуется между шагами.
    fn ensure_read<'a>(&self, slot: &'a mut Option<(wgpu::Buffer, u64)>, total: u64) -> &'a wgpu::Buffer {
        let ok = slot.as_ref().map(|(_, c)| *c >= total).unwrap_or(false);
        if !ok {
            let cap = total.next_power_of_two().max(1 << 20);
            *slot = Some((self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_tip_read_pool"),
                size: cap,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }), cap));
        }
        &slot.as_ref().unwrap().0
    }
}

struct VramPending {
    lay: wgpu::Buffer,
    prev: Option<wgpu::Buffer>,
    lay_n: usize,
    prev_n: usize,
    /// Ключи плиток в порядке отметок `lay` (для совмещённой выгрузки попаданий).
    keys: Vec<Key>,
}

/// Три прохода «слитной» смешивающей кисти: выборка по плиткам, обновление общего
/// цвета смесителя, наложение по плиткам. Все пачки одной точки идут в одном submit.
struct FusedMixPipe {
    layout: wgpu::BindGroupLayout,
    sample: wgpu::ComputePipeline,
    mix: wgpu::ComputePipeline,
    lay: wgpu::ComputePipeline,
    seq: wgpu::ComputePipeline,
}

const FUSED_DABS_CAP: usize = 2048;
const FUSED_TILES_CAP: usize = 4096;
const FUSED_BATCHES_CAP: usize = 2048;

#[derive(Default)]
struct BlurPipes {
    tile: OnceLock<wgpu::ComputePipeline>,
    bx: OnceLock<wgpu::ComputePipeline>,
    apply: OnceLock<wgpu::ComputePipeline>,
    init: OnceLock<wgpu::ComputePipeline>,
    dab: OnceLock<wgpu::ComputePipeline>,
}

#[derive(Default)]
struct MaskScratch {
    dab: Option<PoolBuf>,
    job: Option<PoolBuf>,
    hard: Option<PoolBuf>,
    profile: Option<PoolBuf>,
    cov: Option<PoolBuf>,
    hard_tile: Option<PoolBuf>,
    read: Option<PoolBuf>,
}

struct PoolBuf {
    buf: wgpu::Buffer,
    cap: u64,
}

fn pool_fit<'a>(
    slot: &'a mut Option<PoolBuf>,
    device: &wgpu::Device,
    need: u64,
    usage: wgpu::BufferUsages,
    label: &'static str,
) -> &'a wgpu::Buffer {
    let need = need.max(64);
    let ok = slot.as_ref().map(|p| p.cap >= need).unwrap_or(false);
    if !ok {
        let cap = need.max(4096).next_power_of_two();
        *slot = Some(PoolBuf {
            buf: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: cap,
                usage,
                mapped_at_creation: false,
            }),
            cap,
        });
    }
    &slot.as_ref().unwrap().buf
}

#[derive(Clone)]
pub struct Gpu {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    sampler: Arc<wgpu::Sampler>,
    blur_pipes: Arc<BlurPipes>,
    mask_pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    lay_pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    draws: Arc<AtomicU32>,
    // Один и тот же отпечаток приходит в каждом вызове штриха: не пересоздаём
    // текстуру и не заливаем её заново. Держим сам Stamp, чтобы указатель не
    // мог быть переиспользован другим отпечатком.
    stamp_cache: Arc<Mutex<Option<StampCache>>>,
    // Плитки на видеопамяти: пока `Some`, смешивающий проход читает и пишет только сляб.
    resident: Arc<Mutex<Option<Resident>>>,
    sample_pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    mix_pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    fused_mix_pipeline: Arc<OnceLock<FusedMixPipe>>,
    chain_lay_pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    preview_pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    wet_plain_pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    cov_pipeline: Arc<OnceLock<wgpu::ComputePipeline>>,
    vram: Arc<Mutex<Option<Vram>>>,
    vram_idle: Arc<Mutex<Option<Vram>>>,
    /// Кэш выпеченного поля зерна C3 (создаётся при первом вызове).
    grain: Arc<Mutex<Option<GrainBake>>>,
    /// Кэш плиток полей зерна («пятно»/«шум»/текстура) по хэшу содержимого.
    grain_fields: Arc<Mutex<Option<GrainFields>>>,
    /// Переиспользуемые буферы маски: создание буферов на каждый залп само по себе
    /// стоило миллисекунды на толстой кисти.
    mask_scratch: Arc<Mutex<Option<MaskScratch>>>,
    /// Узор, снятый с холста: текстура RGBA8 (повтор-заворачивание), центр и период на холсте.
    pattern: Arc<Mutex<PatternGpu>>,
}

#[derive(Default)]
struct PatternGpu {
    tex: Option<wgpu::Texture>,
    view: Option<wgpu::TextureView>,
    sampler: Option<wgpu::Sampler>,
    /// центр x, y и периоды x, y в точках холста
    po: [f32; 4],
    on: u32,
    /// отпечаток содержимого: указатель, размеры, контрольная сумма — чтобы не заливать заново
    key: Option<(usize, u32, u32, u64)>,
    /// Держим исходный буфер: пока он жив, новый образец не получит тот же адрес.
    hold: Option<Arc<[[f32; 4]]>>,
}

static CURRENT: Mutex<Option<Gpu>> = Mutex::new(None);

fn tip_sampler(device: &wgpu::Device) -> Arc<wgpu::Sampler> {
    Arc::new(device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("gpu_tip_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        ..Default::default()
    }))
}

/// `f32` 0…1 → IEEE half. Точности 10 бит мантиссы хватает: альфа картинки
/// всё равно 8-битная, а накопление идёт в u16 покрытии.
#[allow(dead_code)]
fn f16(v: f32) -> u16 {
    let v = v.clamp(0.0, 1.0);
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = ((bits >> 13) & 0x3ff) as u16;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = (0x400 | mant as u32) >> (1 - exp);
        return sign | m as u16;
    }
    if exp >= 0x1f {
        return sign | 0x7c00;
    }
    sign | ((exp as u16) << 10) | mant
}

pub fn set_current(device: &Arc<wgpu::Device>, queue: &Arc<wgpu::Queue>) {
    let mut cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if cur.is_none() && std::env::var("PAINT_TIP_GPU").as_deref() != Ok("off") {
        let gpu = Gpu {
            device: device.clone(),
            queue: queue.clone(),
            sampler: tip_sampler(device),
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        *cur = Some(gpu);
    }
}

#[allow(dead_code)]
pub fn current() -> Option<Gpu> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

impl Gpu {
    fn mask_pipeline(&self) -> &wgpu::ComputePipeline {
        self.mask_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_tip_mask"),
                source: wgpu::ShaderSource::Wgsl(dualize_shader(grain_shader(6, MASK_SHADER)).into()),
            });
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_tip_mask"),
                entries: &[
                    storage(0, true),
                    storage(1, true),
                    storage(2, false),
                    tex_entry(4),
                    wgpu::BindGroupLayoutEntry {
                        binding: 5,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    storage(6, true),
                    storage(7, true),
                    storage(8, false),
                    storage(9, true),
                    storage(10, true),
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("gpu_tip_mask"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("gpu_tip_mask"),
                layout: Some(&pl),
                module: &module,
                entry_point: "mask_main",
                compilation_options: Default::default(),
                cache: None,
            })
        })
    }

    fn lay_pipeline(&self) -> &wgpu::ComputePipeline {
        self.lay_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_tip_lay"),
                source: wgpu::ShaderSource::Wgsl(dualize_shader(grain_shader(10, LAY_SHADER)).into()),
            });
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_tip_lay"),
                entries: &[
                    storage(0, true),
                    storage(1, true),
                    storage(2, false),
                    storage(3, false),
                    storage(4, false),
                    tex_entry(5),
                    uniform_entry(6),
                    storage(7, true),
                    wgpu::BindGroupLayoutEntry {
                        binding: 8,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    storage(10, true),
                    tex2d_entry(11),
                    sampler_entry(12),
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("gpu_tip_lay"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("gpu_tip_lay"),
                layout: Some(&pl),
                module: &module,
                entry_point: "lay_main",
                compilation_options: Default::default(),
                cache: None,
            })
        })
    }

    fn stamp_texture(&self, list: &[Arc<Stamp>]) -> Option<(wgpu::Texture, wgpu::TextureView)> {
        let tw = list.iter().map(|s| s.width as u32).max().unwrap_or(0);
        let th = list.iter().map(|s| s.height as u32).max().unwrap_or(0);
        if tw == 0 || th == 0 {
            return None;
        }
        // Прозрачная рамка в 1 пиксель: билинейная выборка за краем картинки
        // даёт 0, как `Stamp::sample` на CPU. Ширина строки выровнена на 256
        // байт — требование `write_texture`.
        let row = ((tw * 4 + 255) & !255) as usize;
        let limits = self.device.limits();
        if tw > limits.max_texture_dimension_2d
            || th > limits.max_texture_dimension_2d
            || list.len() as u32 > limits.max_texture_array_layers
        {
            return None;
        }
        let size = wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: list.len() as u32 };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_tip_stamps"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (n, st) in list.iter().enumerate() {
            let mut px = vec![0u8; row * th as usize];
            for y in 0..st.height {
                let dst = y * row;
                let src = y * st.width;
                for x in 0..st.width {
                    let v = (st.alpha[src + x] as u32).to_le_bytes();
                    px[dst + x * 4..dst + x * 4 + 4].copy_from_slice(&v);
                }
            }
            // Один слой за вызов: `z = n`, глубина копии — 1.
            let layer = wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 };
            self.queue.write_texture(
                wgpu::ImageCopyTexture {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: 0, z: n as u32 },
                    aspect: wgpu::TextureAspect::All,
                },
                &px,
                wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(th) },
                layer,
            );
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("gpu_tip_stamps"),
            format: Some(wgpu::TextureFormat::R32Uint),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            aspect: wgpu::TextureAspect::All,
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: 0,
            array_layer_count: Some(list.len() as u32),
        });
        Some((texture, view))
    }

    fn stamp_texture_profiled(
        &self,
        list: &[Arc<Stamp>],
        profiles: &[f32],
    ) -> Option<(wgpu::Texture, wgpu::TextureView)> {
        let tw = list.iter().map(|s| s.width as u32).max().unwrap_or(1).max(1);
        let th = list.iter().map(|s| s.height as u32).max().unwrap_or(1).max(1);
        let w = tw.max((profiles.len() as u32).max(1));
        let h = th.max((profiles.len() as u32).div_ceil(w).max(1));
        let row = ((w * 4 + 255) & !255) as usize;
        let limits = self.device.limits();
        if w > limits.max_texture_dimension_2d
            || h > limits.max_texture_dimension_2d
            || (list.len() + 1) as u32 > limits.max_texture_array_layers
        {
            return None;
        }
        let layers = list.len() as u32 + 1;
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: layers };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_tip_stamps_profiled"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut base = vec![0u8; row * h as usize];
        for (i, v) in profiles.iter().enumerate() {
            let x = i as u32 % w;
            let y = i as u32 / w;
            let dst = y as usize * row + x as usize * 4;
            base[dst..dst + 4].copy_from_slice(&v.to_bits().to_le_bytes());
        }
        let one = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        self.queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: 0, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &base,
            wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(h) },
            one,
        );
        for (n, st) in list.iter().enumerate() {
            let mut px = vec![0u8; row * h as usize];
            for y in 0..st.height {
                let dst = y * row;
                let src = y * st.width;
                for x in 0..st.width {
                    let v = (st.alpha[src + x] as u32).to_le_bytes();
                    px[dst + x * 4..dst + x * 4 + 4].copy_from_slice(&v);
                }
            }
            self.queue.write_texture(
                wgpu::ImageCopyTexture {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: 0, z: n as u32 + 1 },
                    aspect: wgpu::TextureAspect::All,
                },
                &px,
                wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(h) },
                one,
            );
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("gpu_tip_stamps_profiled"),
            format: Some(wgpu::TextureFormat::R32Uint),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            aspect: wgpu::TextureAspect::All,
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: 0,
            array_layer_count: Some(layers),
        });
        Some((texture, view))
    }

    fn upload_stamps(&self, dabs: &[TipDab]) -> Option<(Arc<wgpu::Texture>, Arc<wgpu::TextureView>, Vec<u32>)> {
        let analytic_any = dabs.iter().any(|d| d.analytic.is_some());
        if analytic_any {
            let mut list: Vec<Arc<Stamp>> = Vec::new();
            let mut layer_of: HashMap<usize, u32> = HashMap::new();
            let mut layers = vec![0u32; dabs.len()];
            let mut profiles: Vec<f32> = Vec::new();
            let mut seen: HashMap<(usize, usize), u32> = HashMap::new();
            for (i, d) in dabs.iter().enumerate() {
                if let Some(a) = &d.analytic {
                    if !a.profile.is_empty() {
                        let key = (a.profile.as_ptr() as usize, a.profile.len());
                        seen.entry(key).or_insert_with(|| {
                            let at = profiles.len() as u32;
                            profiles.extend_from_slice(a.profile);
                            at
                        });
                    }
                    continue;
                }
                let ptr = Arc::as_ptr(&d.stamp) as usize;
                let layer = *layer_of.entry(ptr).or_insert_with(|| {
                    let at = list.len() as u32 + 1;
                    list.push(d.stamp.clone());
                    at
                });
                layers[i] = layer;
            }
            for (i, d) in dabs.iter().enumerate() {
                let sub = match d.dual.as_ref().and_then(|u| u.stamp.as_ref()) {
                    Some(s) => {
                        let ptr = Arc::as_ptr(s) as usize;
                        *layer_of.entry(ptr).or_insert_with(|| {
                            let at = list.len() as u32 + 1;
                            list.push(s.clone());
                            at
                        })
                    }
                    None => 0xffff,
                };
                layers[i] |= sub << 16;
            }
            let (texture, view) = self.stamp_texture_profiled(&list, &profiles)?;
            return Some((Arc::new(texture), Arc::new(view), layers));
        }
        let mut list: Vec<Arc<Stamp>> = Vec::new();
        let mut layer_of: HashMap<usize, u32> = HashMap::new();
        let mut layers = Vec::with_capacity(dabs.len());
        for d in dabs {
            let ptr = Arc::as_ptr(&d.stamp) as usize;
            let layer = *layer_of.entry(ptr).or_insert_with(|| {
                list.push(d.stamp.clone());
                (list.len() - 1) as u32
            });
            layers.push(layer);
        }
        for (i, d) in dabs.iter().enumerate() {
            let sub = match d.dual.as_ref().and_then(|u| u.stamp.as_ref()) {
                Some(s) => {
                    let ptr = Arc::as_ptr(s) as usize;
                    *layer_of.entry(ptr).or_insert_with(|| {
                        list.push(s.clone());
                        (list.len() - 1) as u32
                    })
                }
                None => 0xffff,
            };
            layers[i] |= sub << 16;
        }
        if list.is_empty() {
            return None;
        }
        if list.len() == 1 {
            let mut cache = self.stamp_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = cache.as_ref() {
                if Arc::ptr_eq(&c.stamp, &list[0]) {
                    return Some((c.texture.clone(), c.view.clone(), vec![0; dabs.len()]));
                }
            }
            let (texture, view) = self.stamp_texture(&list)?;
            let texture = Arc::new(texture);
            let view = Arc::new(view);
            *cache = Some(StampCache { stamp: list[0].clone(), texture: texture.clone(), view: view.clone() });
            return Some((texture, view, vec![0; dabs.len()]));
        }
        let (texture, view) = self.stamp_texture(&list)?;
        Some((Arc::new(texture), Arc::new(view), layers))
    }

    fn dual_fields(d: &TipDab, layer: u32) -> ([f32; 4], [u32; 4], [f32; 4], [f32; 4]) {
        match d.dual.as_ref() {
            Some(u) => {
                let circle = u.stamp.is_none();
                let pack = 1u32
                    | (u32::from(u.flip) << 1)
                    | (u32::from(circle) << 2)
                    | (u32::from(u.both_axes) << 3)
                    | ((u.mode as u32) << 8)
                    | ((u.count as u32 & 255u32) << 16);
                (
                    [u.primary_strength, u.secondary_strength, u.radius, u.hardness],
                    [
                        if circle { 0 } else { layer >> 16 },
                        u.stamp.as_ref().map(|s| s.width as u32).unwrap_or(0),
                        u.stamp.as_ref().map(|s| s.height as u32).unwrap_or(0),
                        pack,
                    ],
                    [u.ratio, u.scatter, u.cos, u.sin],
                    [u.dir_x, u.dir_y, u.opacity, u.flow],
                )
            }
            None => ([0.0; 4], [0; 4], [0.0; 4], [0.0; 4]),
        }
    }

    fn dab_bytes(dabs: &[TipDab], layers: &[u32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(dabs.len() * 160);
        for (d, layer) in dabs.iter().zip(layers) {
            let ts = d.gpu_grain.as_ref().map(|g| g.tex_strength as f32).unwrap_or(0.0);
            for v in [d.x, d.y, d.r, d.cos, d.sin, d.ratio, d.opacity, d.clip_r] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in [d.x0 as u32, d.y0 as u32, d.x1 as u32, d.y1 as u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in [*layer & 0xffff, d.stamp.width as u32, d.stamp.height as u32, d.cap] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            // Зерно C3: плотность, сила яркости, сила маски плотности, 0.
            let e = match d.grain {
                Some(g) if g.active() => [g.density, g.brightness_amount, g.density_amount, 0.0],
                _ => [0.0; 4],
            };
            for v in e {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in [ts, 0.0, 0.0, 0.0] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let g = d.paint.unwrap_or([-1.0; 4]);
            for v in g {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let (dh, di, dj, dk) = Self::dual_fields(d, *layer); for v in dh { out.extend_from_slice(&v.to_le_bytes()); } for v in di { out.extend_from_slice(&v.to_le_bytes()); } for v in dj { out.extend_from_slice(&v.to_le_bytes()); } for v in dk { out.extend_from_slice(&v.to_le_bytes()); }
        }
        out
    }

    /// `dab_bytes` плюс сложенные таблицы профилей для аналитических отпечатков.
    fn dab_bytes_profiles(dabs: &[TipDab], layers: &[u32]) -> (Vec<u8>, Vec<f32>) {
        let mut out = Vec::with_capacity(dabs.len() * 160);
        let mut profiles: Vec<f32> = Vec::new();
        let mut seen: HashMap<(usize, usize), u32> = HashMap::new();
        for (d, layer) in dabs.iter().zip(layers) {
            let ts = d.gpu_grain.as_ref().map(|g| g.tex_strength as f32).unwrap_or(0.0);
            if let Some(a) = &d.analytic {
                let (po, pl) = if a.profile.is_empty() {
                    (0u32, 0u32)
                } else {
                    let key = (a.profile.as_ptr() as usize, a.profile.len());
                    let off = *seen.entry(key).or_insert_with(|| {
                        let at = profiles.len() as u32;
                        profiles.extend_from_slice(a.profile);
                        at
                    });
                    (off, a.profile.len() as u32)
                };
                let av = [a.x, a.y, a.inner, a.group as f32];
                let bv = [a.edge, a.outer, a.opacity, a.convex];
                for v in av.into_iter().chain(bv) {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                for v in [d.x0 as u32, d.y0 as u32, d.x1 as u32, d.y1 as u32] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                let flags = u32::from(a.masked);
                for v in [po, pl, flags, d.cap] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                let (gp, gb, gd) = match d.grain {
                    Some(g) if g.active() => (g.density, g.brightness_amount, g.density_amount),
                    _ => (0.0, 0.0, 0.0),
                };
                for v in [gp, gb, gd, f32::from(a.kind)] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                for v in [ts, 0.0, 0.0, 0.0] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                let g = d.paint.unwrap_or([-1.0; 4]);
                for v in g {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                let (dh, di, dj, dk) = Self::dual_fields(d, *layer); for v in dh { out.extend_from_slice(&v.to_le_bytes()); } for v in di { out.extend_from_slice(&v.to_le_bytes()); } for v in dj { out.extend_from_slice(&v.to_le_bytes()); } for v in dk { out.extend_from_slice(&v.to_le_bytes()); }
                continue;
            }
            for v in [d.x, d.y, d.r, d.cos, d.sin, d.ratio, d.opacity, d.clip_r] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in [d.x0 as u32, d.y0 as u32, d.x1 as u32, d.y1 as u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in [*layer & 0xffff, d.stamp.width as u32, d.stamp.height as u32, d.cap] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            // Зерно C3: плотность, сила яркости, сила маски плотности, 0.
            let e = match d.grain {
                Some(g) if g.active() => [g.density, g.brightness_amount, g.density_amount, 0.0],
                _ => [0.0; 4],
            };
            for v in e {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in [ts, 0.0, 0.0, 0.0] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let g = d.paint.unwrap_or([-1.0; 4]);
            for v in g {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let (dh, di, dj, dk) = Self::dual_fields(d, *layer); for v in dh { out.extend_from_slice(&v.to_le_bytes()); } for v in di { out.extend_from_slice(&v.to_le_bytes()); } for v in dj { out.extend_from_slice(&v.to_le_bytes()); } for v in dk { out.extend_from_slice(&v.to_le_bytes()); }
        }
        (out, profiles)
    }

    fn job_bytes(
        jobs: &[(Key, Vec<usize>)],
        grain_layers: &[u32],
        field_layers: &[[u32; 3]],
        job_gd: &[u8],
        caps: &[u32],
        hard_on: u32,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(jobs.len() * 112);
        for (idx, ((tx, ty), list)) in jobs.iter().enumerate() {
            for v in [*tx as u32, *ty as u32, list[0] as u32, list.len() as u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let gl = grain_layers.get(idx).copied().unwrap_or(0xffff_ffff);
            let cap = caps.get(idx).copied().unwrap_or(0);
            for v in [gl, 0u32, cap, hard_on] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let fl = field_layers.get(idx).copied().unwrap_or([0xffff_ffff; 3]);
            for v in [fl[0], fl[1], fl[2], 0u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let off = idx * 64;
            if off + 64 <= job_gd.len() {
                out.extend_from_slice(&job_gd[off..off + 64]);
            } else {
                out.resize(out.len() + 64, 0);
            }
        }
        out
    }

    /// Задание смешивающего прохода: к `tx, ty, первый отпечаток, сколько` добавлен слот
    /// `k.x` — место плитки в буфере пикселей (у обычного пути это номер задания),
    /// `k.w` — слой выпеченного зерна.
    fn lay_job_bytes(jobs: &[(Key, Vec<usize>)], slots: &[u32], grain_layers: &[u32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(jobs.len() * 32);
        for (((tx, ty), list), slot) in jobs.iter().zip(slots) {
            for v in [*tx as u32, *ty as u32, list[0] as u32, list.len() as u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let gl = grain_layers.get(out.len() / 32).copied().unwrap_or(0xffff_ffff);
            for v in [*slot, 0u32, 0u32, gl] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }

    fn limits_ok(&self, bytes: &[u64]) -> bool {
        let max = self.device.limits().max_storage_buffer_binding_size as u64;
        bytes.iter().all(|b| *b <= max)
    }

    fn run(
        &self,
        pipeline: &wgpu::ComputePipeline,
        bind: &wgpu::BindGroup,
        sources: &[(&wgpu::Buffer, u64)],
        total: u64,
        jobs: u32,
    ) -> Option<Vec<u8>> {
        let read = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_tip_read"),
            size: total,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        self.run_with(pipeline, bind, sources, total, jobs, &read)
    }

    fn run_with(
        &self,
        pipeline: &wgpu::ComputePipeline,
        bind: &wgpu::BindGroup,
        sources: &[(&wgpu::Buffer, u64)],
        total: u64,
        jobs: u32,
        read: &wgpu::Buffer,
    ) -> Option<Vec<u8>> {
        self.run_with_grid(pipeline, bind, sources, total, jobs, (8, 8), read)
    }

    /// `grid_y, grid_z` — размер рабочей сетки по второй и третьей оси (по умолчанию 8×8:
    /// одна плитка 64×64 на задание; маска считает по два пикселя в строке — 4×8).
    fn run_with_grid(
        &self,
        pipeline: &wgpu::ComputePipeline,
        bind: &wgpu::BindGroup,
        sources: &[(&wgpu::Buffer, u64)],
        total: u64,
        jobs: u32,
        grid: (u32, u32),
        read: &wgpu::Buffer,
    ) -> Option<Vec<u8>> {
        let t_rec = std::time::Instant::now();
        let mut enc = self.device.create_command_encoder(&Default::default());
        let rec_enc = t_rec.elapsed().as_secs_f64() * 1000.0;
        let t_cp = std::time::Instant::now();
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.dispatch_workgroups(jobs, grid.0, grid.1);
        }
        let rec_cp = t_cp.elapsed().as_secs_f64() * 1000.0;
        let t_cop = std::time::Instant::now();
        let mut offset = 0;
        for (src, size) in sources {
            enc.copy_buffer_to_buffer(src, 0, read, offset, *size);
            offset += *size;
        }
        let rec_copy = t_cop.elapsed().as_secs_f64() * 1000.0;
        let dbg = std::env::var_os("PAINT_TIP_DEBUG").is_some();
        let t0 = std::time::Instant::now();
        self.queue.submit(Some(enc.finish()));
        let t_submit = t0.elapsed().as_secs_f64() * 1000.0;
        let slice = read.slice(..total);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        let t1 = std::time::Instant::now();
        self.device.poll(wgpu::Maintain::Wait);
        if !rx.recv_timeout(Duration::from_millis(3000)).unwrap_or(false) {
            return None;
        }
        let t_wait = t1.elapsed().as_secs_f64() * 1000.0;
        let data = slice.get_mapped_range().to_vec();
        read.unmap();
        if dbg {
            crate::dlog::line(format!("gpu_tip run: enc {rec_enc:.2} pass {rec_cp:.2} copyrec {rec_copy:.2} | submit {t_submit:.2} ms, ждать {t_wait:.2} ms, всего {:.2} ms, {:.1} MB", t0.elapsed().as_secs_f64() * 1000.0, total as f64 / 1048576.0));
        }
        Some(data)
    }

    fn mask_tiles(&self, dabs: &[TipDab], hard: &[HardDab], jobs: &mut [MaskJob]) -> bool {
        if jobs.is_empty() || dabs.is_empty() {
            return true;
        }
        let debug = std::env::var_os("PAINT_TIP_DEBUG").is_some();
        let t0 = std::time::Instant::now();
        let (_texture, view, layers) = match self.upload_stamps(dabs) {
            Some(v) => v,
            None => return false,
        };
        let t1 = std::time::Instant::now();
        let keys: Vec<Key> = jobs.iter().map(|j| j.key).collect();
        let ready = self.grain_ready(dabs, &keys);
        let t_grain = t1.elapsed().as_secs_f64() * 1000.0;
        let fields_ready = self.grain_fields_ready(dabs, jobs);
        let grain_layers: Vec<u32> = (0..keys.len() as u32).map(|i| ready.layer(i)).collect();
        let (dab_data, profiles) = Self::dab_bytes_profiles(dabs, &layers);
        let job_list: Vec<(Key, Vec<usize>)> = jobs.iter().map(|j| (j.key, j.dabs.clone())).collect();
        let caps: Vec<u32> = jobs.iter().map(|j| j.cap).collect();
        let hard_on = !hard.is_empty() || jobs.iter().any(|j| j.hard.is_some());
        let job_data = Self::job_bytes(&job_list, &grain_layers, &fields_ready.field_layers, &fields_ready.gd, &caps, hard_on as u32);
        let mut hard_data = Vec::with_capacity(hard.len().max(1) * 64);
        for d in hard {
            for v in [d.x, d.y, d.inner, d.edge, d.a, 0.0, 0.0, 0.0] {
                hard_data.extend_from_slice(&v.to_le_bytes());
            }
            for v in [d.x0 as u32, d.y0 as u32, d.x1 as u32, d.y1 as u32, d.group, 0, 0, 0] {
                hard_data.extend_from_slice(&v.to_le_bytes());
            }
        }
        let hard_dummy = hard.is_empty();
        if hard_dummy {
            hard_data.resize(64, 0);
            hard_data[48..52].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        let profile_data: Vec<u8> = if profiles.is_empty() {
            0f32.to_le_bytes().to_vec()
        } else {
            let mut v = Vec::with_capacity(profiles.len() * 4);
            for x in &profiles {
                v.extend_from_slice(&x.to_le_bytes());
            }
            v
        };
        let n = jobs.len();
        let word_len = TILE_LEN / 2;
        let data_bytes = (n * word_len * 4) as u64;
        let hard_bytes = if hard_on { (n * word_len * 4) as u64 } else { 64 };
        let hit_bytes = (n * 4) as u64;
        let cov_total_bytes = data_bytes + hit_bytes;
        let t_prep = t1.elapsed().as_secs_f64() * 1000.0;
        if !self.limits_ok(&[
            dab_data.len() as u64,
            job_data.len() as u64,
            hard_data.len() as u64,
            profile_data.len() as u64,
            cov_total_bytes,
            hard_bytes,
        ]) {
            return false;
        }
        // Покрытие и слова попаданий лежат в одном буфере: сначала n плиток покрытия
        // по word_len слов, следом n слов-флагов (см. `hit_base` в шейдере).
        let mut cov = vec![0u32; n * word_len + n];
        let mut hard_tiles = if hard_on { vec![0u32; n * word_len] } else { Vec::new() };
        for (j, job) in jobs.iter().enumerate() {
            let dst = &mut cov[j * word_len..(j + 1) * word_len];
            if let Some(t) = &job.tile {
                for w in 0..word_len {
                    dst[w] = u32::from(t.0[w * 2]) | (u32::from(t.0[w * 2 + 1]) << 16);
                }
            }
            if hard_on {
                if let Some(t) = &job.hard {
                    let hdst = &mut hard_tiles[j * word_len..(j + 1) * word_len];
                    for w in 0..word_len {
                        hdst[w] = u32::from(t.0[w * 2]) | (u32::from(t.0[w * 2 + 1]) << 16);
                    }
                }
            }
        }
        let cov_bytes = Self::words_as_le(&cov);
        let hard_bytes_data = if hard_on { Some(Self::words_as_le(&hard_tiles)) } else { None };
        let mut sc_guard = self.mask_scratch.lock().unwrap_or_else(|e| e.into_inner());
        let sc = sc_guard.get_or_insert_with(MaskScratch::default);
        let MaskScratch { dab, job, hard: hard_slot, profile, cov: cov_slot, hard_tile, read } = sc;
        let stor = wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_DST
            | wgpu::BufferUsages::COPY_SRC;
        let dab_buf = pool_fit(dab, &self.device, dab_data.len() as u64, stor, "gpu_tip_dabs");
        let job_buf = pool_fit(job, &self.device, job_data.len() as u64, stor, "gpu_tip_jobs");
        let hard_buf = pool_fit(hard_slot, &self.device, hard_data.len() as u64, stor, "gpu_tip_hard");
        let profile_buf = pool_fit(profile, &self.device, profile_data.len() as u64, stor, "gpu_tip_profiles");
        let cov_buf = pool_fit(cov_slot, &self.device, cov_total_bytes, stor, "gpu_tip_cov");
        let hard_tile_buf = pool_fit(hard_tile, &self.device, hard_bytes, stor, "gpu_tip_hard_tiles");
        self.queue.write_buffer(dab_buf, 0, &dab_data);
        self.queue.write_buffer(job_buf, 0, &job_data);
        self.queue.write_buffer(hard_buf, 0, &hard_data);
        self.queue.write_buffer(profile_buf, 0, &profile_data);
        self.queue.write_buffer(cov_buf, 0, &cov_bytes);
        if let Some(hb) = &hard_bytes_data {
            self.queue.write_buffer(hard_tile_buf, 0, hb);
        }
        let t_bufs = t1.elapsed().as_secs_f64() * 1000.0;
        let pipeline = self.mask_pipeline();
        let hard_bind_size = if hard_dummy { 64 } else { (hard.len() * 64) as u64 };
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_mask"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                // Точный размер буфера заданий: шейдер считает `arrayLength(&jobs)` для
                // смещения слов попаданий в буфере покрытия, а пул может быть больше данных.
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: job_buf,
                        offset: 0,
                        size: wgpu::BufferSize::new(job_data.len() as u64),
                    }),
                },
                wgpu::BindGroupEntry { binding: 2, resource: cov_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 6, resource: ready.buf.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: hard_buf,
                        offset: 0,
                        size: wgpu::BufferSize::new(hard_bind_size),
                    }),
                },
                wgpu::BindGroupEntry { binding: 8, resource: hard_tile_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 9, resource: profile_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 10, resource: fields_ready.buf.as_entire_binding() },
            ],
        });
        let hard_copy = if hard_on { hard_bytes } else { 0 };
        let total_bytes = cov_total_bytes + hard_copy;
        let read_buf = pool_fit(
            read,
            &self.device,
            total_bytes,
            wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            "gpu_tip_read_pool",
        );
        let t_bind = t1.elapsed().as_secs_f64() * 1000.0;
        let sources: &[(&wgpu::Buffer, u64)] = if hard_on {
            &[(&cov_buf, cov_total_bytes), (&hard_tile_buf, hard_bytes)]
        } else {
            &[(&cov_buf, cov_total_bytes)]
        };
        let data = match self.run_with_grid(
            pipeline,
            &bind,
            sources,
            total_bytes,
            n as u32,
            (4, 8),
            read_buf,
        ) {
            Some(d) => d,
            None => return false,
        };
        if debug {
            crate::dlog::line(format!(
                "gpu_tip mask: dabs={} jobs={} hard={} hdfall={} upload={:.2} grain={:.2} prep={:.2} bufs={:.2} bind={:.2} run={:.2} ms",
                dabs.len(),
                n,
                hard.len(),
                hard_on as u32,
                (t1 - t0).as_secs_f64() * 1000.0,
                t_grain,
                t_prep,
                t_bufs,
                t_bind,
                t1.elapsed().as_secs_f64() * 1000.0
            ));
        }
        let hard_base = cov_total_bytes as usize;
        let hit_base = data_bytes as usize;
        let mut full_count = 0usize;
        for (j, job) in jobs.iter_mut().enumerate() {
            let hw = unsafe { std::ptr::read_unaligned(data.as_ptr().add(hit_base + j * 4) as *const u32) };
            let bits = u32::from_le(hw);
            let hit = bits & 1 != 0;
            let hard_hit = bits & 2 != 0;
            job.hit = hit;
            job.hard_hit = hard_hit;
            job.full = bits & 4 == 0;
            if job.full {
                full_count += 1;
            }
            if hit {
                let tile = job.tile.get_or_insert_with(|| Tile::filled(0));
                let row = j * word_len * 4;
                for w in 0..word_len {
                    let word = unsafe { std::ptr::read_unaligned(data.as_ptr().add(row + w * 4) as *const u32) };
                    let word = u32::from_le(word);
                    tile.0[w * 2] = word as u16;
                    tile.0[w * 2 + 1] = (word >> 16) as u16;
                }
            }
            if hard_on && (job.hard.is_some() || hard_hit) {
                let tile = job.hard.get_or_insert_with(|| Tile::filled(0));
                let row = hard_base + j * word_len * 4;
                for w in 0..word_len {
                    let word = unsafe { std::ptr::read_unaligned(data.as_ptr().add(row + w * 4) as *const u32) };
                    let word = u32::from_le(word);
                    tile.0[w * 2] = word as u16;
                    tile.0[w * 2 + 1] = (word >> 16) as u16;
                }
            }
        }
        if debug {
            crate::dlog::line(format!("gpu_tip mask: full={full_count}/{}", jobs.len()));
        }
        true
    }

    fn words_as_le(v: &[u32]) -> std::borrow::Cow<'_, [u8]> {
        #[cfg(target_endian = "little")]
        {
            std::borrow::Cow::Borrowed(unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 4) })
        }
        #[cfg(not(target_endian = "little"))]
        {
            std::borrow::Cow::Owned(v.iter().flat_map(|x| x.to_le_bytes()).collect())
        }
    }

    fn lay_tiles(&self, dabs: &[TipDab], jobs: &mut [LayJob], paint: [f64; 4], preserve: bool, sel: &Selection) -> bool {
        if jobs.is_empty() || dabs.is_empty() {
            return true;
        }
        let debug = std::env::var_os("PAINT_TIP_DEBUG").is_some();
        let t0 = std::time::Instant::now();
        let (_texture, view, layers) = match self.upload_stamps(dabs) {
            Some(v) => v,
            None => return false,
        };
        let t1 = std::time::Instant::now();
        let keys: Vec<Key> = jobs.iter().map(|j| j.key).collect();
        let ready = self.grain_ready(dabs, &keys);
        let grain_layers: Vec<u32> = (0..keys.len() as u32).map(|i| ready.layer(i)).collect();
        let dab_data = Self::dab_bytes_profiles(dabs, &layers).0;
        let job_list: Vec<(Key, Vec<usize>)> = jobs.iter().map(|j| (j.key, j.dabs.clone())).collect();
        let n = jobs.len();
        // Обычный путь: каждая плитка пачки лежит в своём слоте `0..n` подряд.
        let slots: Vec<u32> = (0..n as u32).collect();
        let job_data = Self::lay_job_bytes(&job_list, &slots, &grain_layers);
        let px_bytes = (n * TILE_LEN * 8) as u64;
        let need_cov = jobs.iter().any(|j| j.cov.is_some());
        let cov_bytes = if need_cov { (n * TILE_LEN * 4) as u64 } else { 4 };
        let hit_bytes = (n * 4) as u64;
        let sel_bytes = (n * TILE_LEN * 4) as u64;
        if !self.limits_ok(&[dab_data.len() as u64, job_data.len() as u64, px_bytes, cov_bytes, hit_bytes, sel_bytes.max(4)]) {
            return false;
        }
        use wgpu::util::DeviceExt;
        let dab_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_lay_dabs"),
            contents: &dab_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_lay_jobs"),
            contents: &job_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        // Пиксели плиток — сразу байтами: раскладка `[u16;4]` и есть пара u32, которую ждёт
        // шейдер (`p0|p1<<16`, `p2|p3<<16`). Раньше здесь собирался Vec<u32> и второй раз
        // переводился в байты — на 300+ плиток это два лишних прохода по 12 МБ.
        let mut px_data: Vec<u8> = Vec::with_capacity(n * TILE_LEN * 8);
        for job in jobs.iter() {
            if let Some(t) = &job.pixels {
                for p in t.0.iter() {
                    px_data.extend_from_slice(&p[0].to_le_bytes());
                    px_data.extend_from_slice(&p[1].to_le_bytes());
                    px_data.extend_from_slice(&p[2].to_le_bytes());
                    px_data.extend_from_slice(&p[3].to_le_bytes());
                }
            } else {
                px_data.resize(px_data.len() + TILE_LEN * 8, 0);
            }
        }
        let px_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_lay_px"),
            contents: &px_data,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        });
        // Карта потолка плотности смешивающему пути не нужна (`LayJob::cov` всегда `None`):
        // держим пустышку на 4 байта вместо мегабайтов на плитку.
        let mut cov_data: Vec<u8> = Vec::new();
        if need_cov {
            let mut cov = Vec::<u32>::with_capacity(n * TILE_LEN);
            for job in jobs.iter() {
                if let Some(t) = &job.cov {
                    cov.extend(t.0.iter().map(|v| *v as u32));
                } else {
                    cov.resize(cov.len() + TILE_LEN, 0);
                }
            }
            cov_data = cov.iter().flat_map(|v| v.to_le_bytes()).collect();
        }
        let cov_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_lay_cov"),
            contents: if cov_data.is_empty() { &[0u8; 4] } else { &cov_data },
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        });
        let hit_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_tip_lay_hits"),
            size: hit_bytes.max(4),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let sel_all = sel.mask.tiles.is_empty();
        let mut sel_data = vec![0u32; if sel_all { 1 } else { n * TILE_LEN }];
        if !sel_all {
            for (j, job) in jobs.iter().enumerate() {
                if let Some(t) = sel.mask.tiles.get(&job.key) {
                    for i in 0..TILE_LEN {
                        sel_data[j * TILE_LEN + i] = u32::from(t.0[i]);
                    }
                }
            }
        }
        let sel_bytes_data: Vec<u8> = sel_data.iter().flat_map(|v| v.to_le_bytes()).collect();
        let sel_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_lay_sel"),
            contents: &sel_bytes_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let mut par = Vec::<u8>::with_capacity(64);
        for v in paint.map(|v| v as f32) {
            par.extend_from_slice(&v.to_le_bytes());
        }
        for v in [u32::from(preserve as u8), u32::from(sel_all as u8), 0, 0] {
            par.extend_from_slice(&v.to_le_bytes());
        }
        let (pat_g, pat_po, pat_pf) = self.pattern_lock();
        Self::push_pattern_uniform(&mut par, pat_po, pat_pf);
        let par_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_lay_par"),
            contents: &par,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let pipeline = self.lay_pipeline();
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_lay"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: job_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: px_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: cov_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: hit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 6, resource: par_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: sel_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 10, resource: ready.buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(pat_g.view.as_ref().unwrap()) },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::Sampler(pat_g.sampler.as_ref().unwrap()) },
            ],
        });
        let data = match self.run(
            pipeline,
            &bind,
            &[(&px_buf, px_bytes), (&cov_buf, cov_bytes), (&hit_buf, hit_bytes)],
            px_bytes + cov_bytes + hit_bytes,
            n as u32,
        ) {
            Some(d) => d,
            None => return false,
        };
        if debug {
            eprintln!(
                "gpu_tip lay: dabs={} jobs={} upload+bufs={:.2} ms, dispatch+read={:.2} ms",
                dabs.len(),
                n,
                (t1 - t0).as_secs_f64() * 1000.0,
                t1.elapsed().as_secs_f64() * 1000.0
            );
        }
        let cov_at = px_bytes as usize;
        let hit_at = cov_at + cov_bytes as usize;
        for (j, job) in jobs.iter_mut().enumerate() {
            let hit = data[hit_at + j * 4..hit_at + j * 4 + 4].try_into().map(u32::from_le_bytes).unwrap_or(0) != 0;
            job.hit = hit;
            if !hit {
                continue;
            }
            // Пишем прямо в плитку: копия 32 КБ на каждую задетую плитку была чистой тратой.
            let mut tile = job.pixels.take().unwrap_or_else(|| Tile::filled([0; 4]));
            for i in 0..TILE_LEN {
                let o = j * TILE_LEN * 8 + i * 8;
                let b = &data[o..o + 8];
                tile.0[i] = [
                    u16::from_le_bytes([b[0], b[1]]),
                    u16::from_le_bytes([b[2], b[3]]),
                    u16::from_le_bytes([b[4], b[5]]),
                    u16::from_le_bytes([b[6], b[7]]),
                ];
            }
            job.pixels = Some(tile);
            if need_cov {
                let mut ct = job.cov.take().unwrap_or_else(|| Tile::filled(0));
                for i in 0..TILE_LEN {
                    let o = cov_at + j * TILE_LEN * 4 + i * 4;
                    ct.0[i] = u32::from_le_bytes(data[o..o + 4].try_into().unwrap()) as u16;
                }
                job.cov = Some(ct);
            }
        }
        true
    }

    // ---- Плитки на видеопамяти (слой A): плитка лежит в слябе между вызовами ----
    // Заливка идёт один раз (`resident_upload`), отпечатки только считаются
    // (`resident_lay`, без выгрузки), а на процессор плитки возвращаются одной
    // пачкой (`resident_flush`). Формулы те же, что у `lay_tiles`.

    const RESIDENT_TILE_BYTES: u64 = (TILE_LEN * 8) as u64;

    /// Создать сляб на `cap` плиток. `false` — видеокарта не даёт такой буфер.
    pub fn resident_begin(&self, cap: u32) -> bool {
        let size = cap as u64 * Self::RESIDENT_TILE_BYTES;
        if cap == 0 || !self.limits_ok(&[size]) {
            return false;
        }
        let slab = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_tip_resident"),
            size,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let mut guard = self.resident.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(Resident {
            slab,
            cap,
            slots: HashMap::new(),
            next: 0,
            dirty: Vec::new(),
            dirty_set: Default::default(),
        });
        true
    }

    fn tile_bytes(t: &Tile<Px>) -> Vec<u8> {
        let mut out = Vec::with_capacity(TILE_LEN * 8);
        for p in t.0.iter() {
            for c in p {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        out
    }

    /// Загрузить плитки в сляб (только те, которых там ещё нет). `false` — мест нет.
    pub fn resident_upload(&self, tiles: &[(Key, &Tile<Px>)]) -> bool {
        let mut guard = self.resident.lock().unwrap_or_else(|e| e.into_inner());
        let Some(r) = guard.as_mut() else { return false };
        let need = tiles.iter().filter(|(k, _)| !r.slots.contains_key(k)).count() as u32;
        if r.next + need > r.cap {
            return false;
        }
        for (k, t) in tiles {
            let slot = match r.slots.get(k) {
                Some(s) => *s,
                None => {
                    let s = r.next;
                    r.next += 1;
                    r.slots.insert(*k, s);
                    s
                }
            };
            let bytes = Self::tile_bytes(t);
            self.queue
                .write_buffer(&r.slab, slot as u64 * Self::RESIDENT_TILE_BYTES, &bytes);
        }
        true
    }

    /// Наложить отпечатки в плитки сляба, ничего не выгружая. `jobs` — (ключ плитки, номера
    /// отпечатков); все ключи обязаны быть загружены. Плитки помечаются изменёнными.
    pub fn resident_lay(
        &self,
        dabs: &[TipDab],
        jobs: &[(Key, Vec<usize>)],
        paint: [f64; 4],
        preserve: bool,
        sel: &Selection,
    ) -> bool {
        if jobs.is_empty() || dabs.is_empty() {
            return true;
        }
        let debug = std::env::var_os("PAINT_TIP_DEBUG").is_some();
        let t0 = std::time::Instant::now();
        let (_texture, view, layers) = match self.upload_stamps(dabs) {
            Some(v) => v,
            None => return false,
        };
        let t1 = std::time::Instant::now();
        let keys: Vec<Key> = jobs.iter().map(|(k, _)| *k).collect();
        let ready = self.grain_ready(dabs, &keys);
        let grain_layers: Vec<u32> = (0..keys.len() as u32).map(|i| ready.layer(i)).collect();
        let dab_data = Self::dab_bytes_profiles(dabs, &layers).0;
        let n = jobs.len();
        let job_data = {
            let guard = self.resident.lock().unwrap_or_else(|e| e.into_inner());
            let Some(r) = guard.as_ref() else { return false };
            let mut slots = Vec::with_capacity(n);
            for (k, _) in jobs {
                match r.slots.get(k) {
                    Some(s) => slots.push(*s),
                    None => return false,
                }
            }
            Self::lay_job_bytes(jobs, &slots, &grain_layers)
        };
        let hit_bytes = (n * 4) as u64;
        let sel_all = sel.mask.tiles.is_empty();
        let sel_n = if sel_all { 1 } else { n * TILE_LEN };
        if !self.limits_ok(&[
            dab_data.len() as u64,
            job_data.len() as u64,
            hit_bytes,
            (sel_n * 4) as u64,
        ]) {
            return false;
        }
        use wgpu::util::DeviceExt;
        let dab_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_resident_dabs"),
            contents: &dab_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_resident_jobs"),
            contents: &job_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let cov_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_resident_cov"),
            contents: &[0u8; 4],
            usage: wgpu::BufferUsages::STORAGE,
        });
        let hit_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_tip_resident_hits"),
            size: hit_bytes.max(4),
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let mut sel_data = vec![0u32; sel_n];
        if !sel_all {
            for (j, (k, _)) in jobs.iter().enumerate() {
                if let Some(t) = sel.mask.tiles.get(k) {
                    for i in 0..TILE_LEN {
                        sel_data[j * TILE_LEN + i] = u32::from(t.0[i]);
                    }
                }
            }
        }
        let sel_bytes: Vec<u8> = sel_data.iter().flat_map(|v| v.to_le_bytes()).collect();
        let sel_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_resident_sel"),
            contents: &sel_bytes,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let mut par = Vec::<u8>::with_capacity(64);
        for v in paint.map(|v| v as f32) {
            par.extend_from_slice(&v.to_le_bytes());
        }
        for v in [u32::from(preserve as u8), u32::from(sel_all as u8), 0, 0] {
            par.extend_from_slice(&v.to_le_bytes());
        }
        let (pat_g, pat_po, pat_pf) = self.pattern_lock();
        Self::push_pattern_uniform(&mut par, pat_po, pat_pf);
        let par_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_resident_par"),
            contents: &par,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let mut guard = self.resident.lock().unwrap_or_else(|e| e.into_inner());
        let Some(r) = guard.as_mut() else { return false };
        let pipeline = self.lay_pipeline();
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_resident_lay"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: job_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: r.slab.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: cov_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: hit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 6, resource: par_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: sel_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 10, resource: ready.buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(pat_g.view.as_ref().unwrap()) },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::Sampler(pat_g.sampler.as_ref().unwrap()) },
            ],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(n as u32, 8, 8);
        }
        let t2 = std::time::Instant::now();
        self.queue.submit(Some(enc.finish()));
        for (k, _) in jobs {
            if r.dirty_set.insert(*k) {
                r.dirty.push(*k);
            }
        }
        if debug {
            eprintln!(
                "gpu_tip resident lay: dabs={} jobs={} upload+bufs={:.2} ms, submit={:.2} ms",
                dabs.len(),
                n,
                (t1 - t0).as_secs_f64() * 1000.0,
                t2.elapsed().as_secs_f64() * 1000.0
            );
        }
        true
    }

    /// Выгрузить указанные плитки из сляба прямо в готовые плитки слоя (`targets`) — одна
    /// отгрузка на кадр (или на конец штриха). Свои плитки не выделяются заново: иначе на
    /// 1500 плиток уходит ~20 мс только на страницы новой памяти.
    pub fn resident_flush_into(&self, keys: &[Key], targets: &mut HashMap<Key, Tile<Px>>) -> bool {
        let mut guard = self.resident.lock().unwrap_or_else(|e| e.into_inner());
        let Some(r) = guard.as_mut() else { return false };
        let picked: Vec<(Key, u32)> = keys
            .iter()
            .filter_map(|k| r.slots.get(k).map(|s| (*k, *s)))
            .collect();
        if picked.is_empty() {
            return true;
        }
        // Соседние по слоту плитки копируем одним куском: 1500 копий по 32 КБ
        // заменяются одной большой (или несколькими) — меньше команд в очереди.
        let mut order: Vec<(u32, Key)> = picked.iter().map(|(k, s)| (*s, *k)).collect();
        order.sort_unstable();
        let total = order.len() as u64 * Self::RESIDENT_TILE_BYTES;
        let read = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_tip_resident_read"),
            size: total,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        let mut j = 0usize;
        while j < order.len() {
            let mut len = 1usize;
            while j + len < order.len() && order[j + len].0 == order[j].0 + len as u32 {
                len += 1;
            }
            enc.copy_buffer_to_buffer(
                &r.slab,
                order[j].0 as u64 * Self::RESIDENT_TILE_BYTES,
                &read,
                j as u64 * Self::RESIDENT_TILE_BYTES,
                len as u64 * Self::RESIDENT_TILE_BYTES,
            );
            j += len;
        }
        self.queue.submit(Some(enc.finish()));
        let t_submit = std::time::Instant::now();
        let slice = read.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res.is_ok());
        });
        self.device.poll(wgpu::Maintain::Wait);
        if !rx.recv_timeout(Duration::from_millis(3000)).unwrap_or(false) {
            return false;
        }
        let t_map = std::time::Instant::now();
        // Отображённая память видеокарты читается процессором медленно (кеш её не ускоряет):
        // сначала одним куском копируем её в обычную память, потом разбираем на месте.
        let raw: Vec<u8> = slice.get_mapped_range().to_vec();
        read.unmap();
        let t_raw = std::time::Instant::now();
        for (j, (_slot, k)) in order.iter().enumerate() {
            let src = &raw[j * TILE_LEN * 8..(j + 1) * TILE_LEN * 8];
            let tile = targets
                .entry(*k)
                .or_insert_with(|| Tile::filled([0; 4]));
            // Раскладка шейдера (`p0|p1<<16`, `p2|p3<<16`) — это ровно `[u16;4]` в порядке
            // little-endian: читаем по 8 байт одним u64 вместо восьми `from_le_bytes`.
            for (i, c) in src.chunks_exact(8).enumerate() {
                let v = u64::from_le_bytes(c.try_into().unwrap());
                tile.0[i] = [v as u16, (v >> 16) as u16, (v >> 32) as u16, (v >> 48) as u16];
            }
        }
        if std::env::var_os("PAINT_TIP_DEBUG").is_some() {
            eprintln!(
                "gpu_tip resident flush: плиток={} ждать+копия {:.2} ms, снять с видеокарты {:.2} ms, разбор {:.2} ms",
                order.len(),
                t_map.duration_since(t_submit).as_secs_f64() * 1000.0,
                t_raw.duration_since(t_map).as_secs_f64() * 1000.0,
                t_raw.elapsed().as_secs_f64() * 1000.0
            );
        }
        for (k, _) in &picked {
            if r.dirty_set.remove(k) {
                if let Some(pos) = r.dirty.iter().position(|x| x == k) {
                    r.dirty.remove(pos);
                }
            }
        }
        true
    }

    /// То же, но результат — в новый словарь (для замеров и проверок).
    pub fn resident_flush(&self, keys: &[Key]) -> Option<HashMap<Key, Tile<Px>>> {
        let mut out = HashMap::new();
        if !self.resident_flush_into(keys, &mut out) {
            return None;
        }
        Some(out)
    }

    /// Ключи плиток, изменённых с последней выгрузки.
    pub fn resident_dirty(&self) -> Vec<Key> {
        self.resident
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|r| r.dirty.clone())
            .unwrap_or_default()
    }

    /// Конец штриха: выгрузить всё изменённое и освободить сляб.
    pub fn resident_end(&self) -> HashMap<Key, Tile<Px>> {
        let keys = self.resident_dirty();
        let out = self.resident_flush(&keys).unwrap_or_default();
        let mut guard = self.resident.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        out
    }
}

impl Gpu {
    const VRAM_TILE_BYTES: u64 = 32768;
    const VRAM_COV_BYTES: u64 = 16384;
    // Гигантские отпечатки (≈2500 px) на широком ходе задевают тысячи плиток: 4096 не хватало,
    // и штрих молча сваливался на процессор. Предел поднят; при нехватке лимита — честный откат.
    const VRAM_MAX_CAP: u32 = 8192;

    fn sample_pipeline(&self) -> &wgpu::ComputePipeline {
        self.sample_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_tip_sample"),
                source: wgpu::ShaderSource::Wgsl(dualize_shader(grain_shader(6, SAMPLE_SHADER)).into()),
            });
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_tip_sample"),
                entries: &[
                    storage(0, true),
                    storage(1, true),
                    storage(2, true),
                    storage(3, true),
                    storage(4, false),
                    tex_entry(5),
                    storage(6, true),
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("gpu_tip_sample"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("gpu_tip_sample"),
                layout: Some(&pl),
                module: &module,
                entry_point: "sample_main",
                compilation_options: Default::default(),
                cache: None,
            })
        })
    }

    fn preview_pipeline(&self) -> &wgpu::ComputePipeline {
        self.preview_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_tip_preview"),
                source: wgpu::ShaderSource::Wgsl(PREVIEW_SHADER.into()),
            });
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_tip_preview"),
                entries: &[
                    storage(0, true),
                    storage(1, true),
                    storage(2, true),
                    storage(3, false),
                    storage(4, false),
                    storage(5, true),
                    storage(6, true),
                    wgpu::BindGroupLayoutEntry {
                        binding: 7,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("gpu_tip_preview"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("gpu_tip_preview"),
                layout: Some(&pl),
                module: &module,
                entry_point: "preview_main",
                compilation_options: Default::default(),
                cache: None,
            })
        })
    }

    fn pixels_bytes(t: Option<&Tile<Px>>) -> Vec<u8> {
        match t {
            Some(t) => {
                let mut out = Vec::with_capacity(TILE_LEN * 8);
                for p in t.0.iter() {
                    for c in p {
                        out.extend_from_slice(&c.to_le_bytes());
                    }
                }
                out
            }
            None => vec![0u8; TILE_LEN * 8],
        }
    }

    fn cov_bytes(t: &Tile<u16>) -> &[u8] {
        debug_assert_eq!(t.0.len(), TILE_LEN);
        unsafe { std::slice::from_raw_parts(t.0.as_ptr() as *const u8, TILE_LEN * 2) }
    }

    fn vram_slab(&self, label: &str, size: u64) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    }

    fn vram_grow(&self, v: &mut Vram, need: u32) -> bool {
        if v.next + need <= v.cap {
            return true;
        }
        let mut cap = v.cap.max(256);
        while v.next + need > cap {
            cap = match cap.checked_mul(2) {
                Some(c) => c,
                None => return false,
            };
        }
        if cap > Self::VRAM_MAX_CAP {
            if std::env::var_os("PAINT_TIP_DEBUG").is_some() { eprintln!("vram_grow: cap {cap} > max, next={} need={need}", v.next); }
            return false;
        }
        let px = cap as u64 * Self::VRAM_TILE_BYTES;
        if !self.limits_ok(&[px]) {
            if std::env::var_os("PAINT_TIP_DEBUG").is_some() { eprintln!("vram_grow: limits fail px={px} max={}", self.device.limits().max_storage_buffer_binding_size); }
            return false;
        }
        let paint = self.vram_slab("gpu_tip_vram_paint", px);
        let base = self.vram_slab("gpu_tip_vram_base", px);
        let view = self.vram_slab("gpu_tip_vram_view", px);
        let old_px = v.cap as u64 * Self::VRAM_TILE_BYTES;
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&v.paint, 0, &paint, 0, old_px);
        enc.copy_buffer_to_buffer(&v.base, 0, &base, 0, old_px);
        enc.copy_buffer_to_buffer(&v.view, 0, &view, 0, old_px);
        self.queue.submit(Some(enc.finish()));
        v.paint = paint;
        v.base = base;
        v.view = view;
        v.cap = cap;
        true
    }

    fn vram_new(&self, cap: u32) -> Vram {
        let px = cap as u64 * Self::VRAM_TILE_BYTES;
        use wgpu::util::DeviceExt;
        let pooled_data: Vec<u8> = paint_core::wetedge::pooled_values().iter().flat_map(|v| v.to_le_bytes()).collect();
        let pooled = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_vram_pooled"),
            contents: &pooled_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        Vram {
            cap,
            paint: self.vram_slab("gpu_tip_vram_paint", px),
            base: self.vram_slab("gpu_tip_vram_base", px),
            view: self.vram_slab("gpu_tip_vram_view", px),
            preview_is_paint: false,
            cov_cap: cap,
            cov: self.vram_slab("gpu_tip_vram_cov", cap as u64 * Self::VRAM_COV_BYTES),
            pooled,
            slots: HashMap::new(),
            slot_keys: Vec::new(),
            next: 0,
            cov_slots: HashMap::new(),
            cov_next: 0,
            mix_state: self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("gpu_tip_vram_mix_state"),
                contents: &[0u8; 32],
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            }),
            pending: Vec::new(),
            last_paint: None,
            flush_read: None,
            hits_read: None,
            blur_scratch: None,
            xiaop_carry: None,
        }
    }

    pub fn vram_begin(&self, cap: u32) -> bool {
        let cap = cap.max(256).min(Self::VRAM_MAX_CAP);
        let px = cap as u64 * Self::VRAM_TILE_BYTES;
        if !self.limits_ok(&[px]) {
            return false;
        }
        // Переиспользуем слябы и пулы между штрихами: выделение сотен мегабайт
        // видеопамяти на первом касании стоило больше, чем сам штрих.
        let cached = self.vram_idle.lock().unwrap_or_else(|e| e.into_inner()).take();
        let v = match cached {
            Some(mut old) if old.cap >= cap && old.cov_cap >= cap => {
                old.slots.clear();
                old.slot_keys.clear();
                old.next = 0;
                old.cov_slots.clear();
                old.cov_next = 0;
                old.pending.clear();
                old.last_paint = None;
                old.preview_is_paint = false;
                self.queue.write_buffer(&old.mix_state, 0, &[0u8; 32]);
                old
            }
            _ => self.vram_new(cap),
        };
        *self.vram.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
        true
    }

    pub fn vram_end(&self) {
        let old = self.vram.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut v) = old {
            v.pending.clear();
            *self.vram_idle.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
        }
    }

    pub fn vram_put(&self, keys: &[Key], paint: &[Option<&Tile<Px>>], base: &[Option<&Tile<Px>>]) -> bool {
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        let need = keys.iter().filter(|k| !v.slots.contains_key(k)).count() as u32;
        if need == 0 {
            return true;
        }
        if !self.vram_grow(v, need) {
            return false;
        }
        let first = v.next;
        let mut added = 0u32;
        let mut base_items: Vec<(u32, &Tile<Px>)> = Vec::with_capacity(need as usize);
        let mut paint_items: Vec<(u32, &Tile<Px>)> = Vec::with_capacity(need as usize);
        // слоты без плитки нужно обнулить; записанные слоты очищать не надо — их перезапишет write_buffer
        let mut empty_runs: Vec<(u32, u32)> = Vec::new();
        let mut partial_runs: Vec<(u32, u32)> = Vec::new();
        fn push_run(runs: &mut Vec<(u32, u32)>, slot: u32) {
            if let Some((start, len)) = runs.last_mut() {
                if *start + *len == slot {
                    *len += 1;
                    return;
                }
            }
            runs.push((slot, 1));
        }
        for i in 0..keys.len() {
            let k = keys[i];
            if v.slots.contains_key(&k) {
                continue;
            }
            let slot = first + added;
            v.slots.insert(k, slot);
            if v.slot_keys.len() <= slot as usize {
                v.slot_keys.resize(slot as usize + 1, (i32::MIN, i32::MIN));
            }
            v.slot_keys[slot as usize] = k;
            added += 1;
            let b = base.get(i).copied().flatten();
            let p = paint.get(i).copied().flatten();
            if let Some(bt) = b {
                base_items.push((slot, bt));
            }
            if let Some(pt) = p {
                paint_items.push((slot, pt));
            }
            if p.is_none() && b.is_none() {
                push_run(&mut empty_runs, slot);
            } else if p.is_some() && b.is_none() {
                // пишем только paint (без влажного края base не читается) — чистить не нужно
            } else if p.is_none() {
                // base есть, paint нет: слот надо обнулить до записи
                push_run(&mut partial_runs, slot);
            }
        }
        v.next = first + added;
        let queue = &self.queue;
        let write_runs = |buf: &wgpu::Buffer, items: &[(u32, &Tile<Px>)]| {
            let mut i = 0usize;
            while i < items.len() {
                let start = i;
                let slot0 = items[i].0;
                let mut bytes: Vec<u8> = Vec::new();
                while i < items.len() && items[i].0 == slot0 + (i - start) as u32 {
                    let t = items[i].1;
                    debug_assert_eq!(t.0.len(), TILE_LEN);
                    let raw = unsafe { std::slice::from_raw_parts(t.0.as_ptr() as *const u8, TILE_LEN * 8) };
                    bytes.extend_from_slice(raw);
                    i += 1;
                }
                queue.write_buffer(buf, slot0 as u64 * Self::VRAM_TILE_BYTES, &bytes);
            }
        };
        let clear_runs = |runs: &[(u32, u32)]| {
            if runs.is_empty() {
                return;
            }
            let mut enc = self.device.create_command_encoder(&Default::default());
            for &(slot, len) in runs {
                let off = slot as u64 * Self::VRAM_TILE_BYTES;
                let size = Some(len as u64 * Self::VRAM_TILE_BYTES);
                enc.clear_buffer(&v.paint, off, size);
                enc.clear_buffer(&v.base, off, size);
                enc.clear_buffer(&v.view, off, size);
            }
            self.queue.submit(Some(enc.finish()));
        };
        // Обычный случай (обе плитки есть): только write_buffer, без submit — он уйдёт
        // вместе со следующим шагом. Пустые слоты чистим после записи (они не пересекаются).
        if !partial_runs.is_empty() {
            clear_runs(&partial_runs);
        }
        write_runs(&v.base, &base_items);
        write_runs(&v.paint, &paint_items);
        if !empty_runs.is_empty() {
            clear_runs(&empty_runs);
            // частичные слоты уже очищены до записи; их write_buffer'ы идут после pre-submit'а
        }
        true
    }
    fn vram_grow_cov(&self, v: &mut Vram, need: u32) -> bool {
        if v.cov_next + need <= v.cov_cap {
            return true;
        }
        let mut cap = v.cov_cap.max(512);
        while v.cov_next + need > cap {
            cap = match cap.checked_mul(2) {
                Some(c) => c,
                None => return false,
            };
        }
        let bytes = cap as u64 * Self::VRAM_COV_BYTES;
        if !self.limits_ok(&[bytes]) {
            return false;
        }
        let cov = self.vram_slab("gpu_tip_vram_cov", bytes);
        let old = v.cov_cap as u64 * Self::VRAM_COV_BYTES;
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&v.cov, 0, &cov, 0, old);
        self.queue.submit(Some(enc.finish()));
        v.cov = cov;
        v.cov_cap = cap;
        true
    }

    pub fn vram_put_cov(&self, keys: &[Key], cov: &[&Tile<u16>]) -> bool {
        let t_pc = std::time::Instant::now();
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_unstable_by_key(|&i| keys[i]);
        let mut need = 0u32;
        for &i in &order {
            if !v.cov_slots.contains_key(&keys[i]) {
                need += 1;
            }
        }
        if !self.vram_grow_cov(v, need) {
            return false;
        }
        let mut items: Vec<(u32, &Tile<u16>)> = Vec::with_capacity(order.len());
        for &i in &order {
            let slot = match v.cov_slots.get(&keys[i]) {
                Some(s) => *s,
                None => {
                    let s = v.cov_next;
                    v.cov_next += 1;
                    v.cov_slots.insert(keys[i], s);
                    s
                }
            };
            items.push((slot, cov[i]));
        }
        if items.is_empty() {
            return true;
        }
        items.sort_unstable_by_key(|x| x.0);
        let mut data: Vec<u8> = Vec::with_capacity(items.len() * Self::VRAM_COV_BYTES as usize);
        let mut runs: Vec<(u32, usize, usize)> = Vec::new();
        let mut words: Vec<u32> = vec![0; TILE_LEN];
        for (idx, (slot, t)) in items.iter().enumerate() {
            if idx == 0 || *slot != items[idx - 1].0 + 1 {
                runs.push((*slot, idx, 0));
            }
            if let Some(last) = runs.last_mut() {
                last.2 += 1;
            }
            for i in 0..TILE_LEN {
                words[i] = t.0[i] as u32;
            }
            #[cfg(target_endian = "little")]
            let raw = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, TILE_LEN * 4) };
            #[cfg(not(target_endian = "little"))]
            let raw_owned: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            #[cfg(not(target_endian = "little"))]
            let raw: &[u8] = &raw_owned;
            data.extend_from_slice(raw);
        }
        let nruns = runs.len();
        use wgpu::util::DeviceExt;
        let stage = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_cov_stage"),
            contents: &data,
            usage: wgpu::BufferUsages::COPY_SRC,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        for (slot, start_tile, len) in runs {
            let o = (start_tile * Self::VRAM_COV_BYTES as usize) as u64;
            let n = len as u64 * Self::VRAM_COV_BYTES;
            enc.copy_buffer_to_buffer(&stage, o, &v.cov, slot as u64 * Self::VRAM_COV_BYTES, n);
        }
        self.queue.submit(Some(enc.finish()));
        if std::env::var_os("PAINT_VRAM_TIME").is_some() { eprintln!("vram_put_cov n={} runs={} {:.2} ms", keys.len(), nruns, t_pc.elapsed().as_secs_f64() * 1000.0); }
        true
    }
    pub fn vram_cov_add(&self, dabs: &[TipDab], jobs: &[paint_core::tip_gpu::VramCovJob], mode: u32) -> bool {
        self.vram_cov_add_full(dabs, jobs, &[], mode)
    }
    pub fn vram_cov_add_full(&self, dabs: &[TipDab], jobs: &[paint_core::tip_gpu::VramCovJob], hard: &[paint_core::tip_gpu::HardDab], mode: u32) -> bool {
        let mut flat: Vec<TipDab> = Vec::new();
        let mut meta: Vec<(Key, u32, u32)> = Vec::new();
        for j in jobs {
            if j.dabs.is_empty() {
                continue;
            }
            let first = flat.len() as u32;
            for &di in &j.dabs {
                if let Some(d) = dabs.get(di) {
                    flat.push(d.clone());
                }
            }
            let count = flat.len() as u32 - first;
            if count > 0 {
                meta.push((j.key, first, count));
            }
        }
        if meta.is_empty() {
            return true;
        }
        let (_texture, view, layers) = match self.upload_stamps(&flat) {
            Some(v) => v,
            None => return false,
        };
        let keys: Vec<Key> = meta.iter().map(|(k, _, _)| *k).collect();
        let ready = self.grain_ready(&flat, &keys);
        let grain_layers: Vec<u32> = (0..keys.len() as u32).map(|i| ready.layer(i)).collect();
        let dab_data = Self::dab_bytes_profiles(&flat, &layers).0;
        let fields_used = mode == 2 && flat.iter().any(|d| d.gpu_grain.is_some());
        let (field_layers, job_gd, field_buf): (Vec<[u32; 3]>, Vec<u8>, Option<Arc<wgpu::Buffer>>) = if fields_used {
            let lists: Vec<(Key, Vec<usize>)> = meta
                .iter()
                .map(|(k, first, count)| (*k, (*first as usize..(*first + *count) as usize).collect()))
                .collect();
            let fr = self.grain_fields_ready_lists(&flat, &lists);
            (fr.field_layers, fr.gd, Some(fr.buf))
        } else {
            (vec![[0xffff_ffff; 3]; meta.len()], vec![0u8; meta.len() * 64], None)
        };
        let mut hard_data: Vec<u8> = Vec::with_capacity(hard.len().max(1) * 64);
        if hard.is_empty() {
            hard_data.resize(64, 0);
        } else {
            for h in hard {
                for v in [h.x, h.y, h.inner, h.edge, h.a, 0.0, 0.0, 0.0] {
                    hard_data.extend_from_slice(&v.to_le_bytes());
                }
                for v in [h.x0 as u32, h.y0 as u32, h.x1 as u32, h.y1 as u32] {
                    hard_data.extend_from_slice(&v.to_le_bytes());
                }
                for v in [h.group, 0, 0, 0] {
                    hard_data.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        use wgpu::util::DeviceExt;
        let hard_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_cov_hard"),
            contents: &hard_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let field_dummy;
        let field_ref: &wgpu::Buffer = match field_buf.as_ref() {
            Some(b) => b,
            None => {
                field_dummy = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("gpu_tip_cov_field_dummy"),
                    contents: &[0u8; 4],
                    usage: wgpu::BufferUsages::STORAGE,
                });
                &field_dummy
            }
        };
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        let mut need = 0u32;
        for (key, _, _) in &meta {
            if !v.cov_slots.contains_key(key) {
                need += 1;
            }
        }
        if need > 0 && !self.vram_grow_cov(v, need) {
            return false;
        }
        let mut job_data: Vec<u8> = Vec::with_capacity(meta.len() * 112);
        for (ji, (key, first, count)) in meta.iter().enumerate() {
            let (slot, fresh) = match v.cov_slots.get(key) {
                Some(s) => (*s, 0u32),
                None => {
                    let s = v.cov_next;
                    v.cov_next += 1;
                    v.cov_slots.insert(*key, s);
                    (s, 1u32)
                }
            };
            let gl = grain_layers.get(ji).copied().unwrap_or(0xffff_ffff);
            let fl = field_layers.get(ji).copied().unwrap_or([0xffff_ffff; 3]);
            for x in [key.0 as u32, key.1 as u32, *first, *count, gl, slot, mode, fresh, fl[0], fl[1], fl[2], 0] {
                job_data.extend_from_slice(&x.to_le_bytes());
            }
            let off = ji * 64;
            if off + 64 <= job_gd.len() {
                job_data.extend_from_slice(&job_gd[off..off + 64]);
            } else {
                job_data.resize(job_data.len() + 64, 0);
            }
        }
        let n = meta.len();
        let pipe = self.cov_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_tip_cov_shader"),
                source: wgpu::ShaderSource::Wgsl(dualize_shader(grain_shader(6, COV_SHADER)).into()),
            });
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_tip_cov"),
                entries: &[
                    storage(0, true),
                    storage(1, true),
                    storage(2, false),
                    storage(3, false),
                    tex_entry(4),
                    wgpu::BindGroupLayoutEntry {
                        binding: 5,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    storage(6, true),
                    storage(7, true),
                    storage(8, true),
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("gpu_tip_cov"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("gpu_tip_cov"),
                layout: Some(&pl),
                module: &module,
                entry_point: "cov_main",
                compilation_options: Default::default(),
                cache: None,
            })
        });
        let dab_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_cov_dabs"),
            contents: &dab_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_cov_jobs"),
            contents: &job_data,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let hit_zero = vec![0u8; (n * 4).max(4)];
        let hit_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("gpu_tip_cov_hits"),
            contents: &hit_zero,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_cov_bind"),
            layout: &pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: job_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: v.cov.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: hit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 6, resource: ready.buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: hard_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: field_ref.as_entire_binding() },
            ],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(n as u32, 8, 8);
        }
        let t0 = std::time::Instant::now();
        self.queue.submit(Some(enc.finish()));
        if std::env::var_os("PAINT_VRAM_TIME").is_some() {
            eprintln!("vram_cov_add mode={} n={} submit {:.2} ms", mode, n, t0.elapsed().as_secs_f64() * 1000.0);
        }
        true
    }
    pub fn vram_cov_neighbours(&self, keys: &[Key]) -> Vec<Key> {
        let guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_ref() else { return Vec::new() };
        let mut out: Vec<Key> = Vec::new();
        for k in keys {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let nk = (k.0 + dx, k.1 + dy);
                    if v.cov_slots.contains_key(&nk) {
                        out.push(nk);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
        pub fn vram_cov_keys(&self) -> Vec<Key> {
        let guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_ref() else { return Vec::new() };
        let mut out: Vec<Key> = v.cov_slots.keys().copied().collect();
        out.sort_unstable();
        out
    }

    pub fn vram_sample(&self, dabs: &[TipDab], jobs: &[VramJob], view: &[bool], sums: &mut Vec<[u32; 4]>, counts: &mut Vec<u32>) -> bool {
        let n = jobs.len();
        sums.clear();
        counts.clear();
        if n == 0 || dabs.is_empty() {
            return true;
        }
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        let mut flat: Vec<TipDab> = Vec::new();
        let mut ranges = Vec::with_capacity(n);
        let mut slots = Vec::with_capacity(n);
        for j in jobs {
            match v.slots.get(&j.key) {
                Some(s) => slots.push(*s),
                None => return false,
            }
            if j.dabs.is_empty() {
                return false;
            }
            let first = flat.len() as u32;
            for &i in &j.dabs {
                flat.push(dabs[i].clone());
            }
            ranges.push((first, j.dabs.len() as u32));
        }
        let Some((_tex, tv, layers)) = self.upload_stamps(&flat) else { return false };
        let keys: Vec<Key> = jobs.iter().map(|j| j.key).collect();
        let ready = self.grain_ready(&flat, &keys);
        let grain_layers: Vec<u32> = (0..keys.len() as u32).map(|i| ready.layer(i)).collect();
        let dab_data = Self::dab_bytes_profiles(&flat, &layers).0;
        let mut job_data = Vec::with_capacity(n * 32);
        for (i, j) in jobs.iter().enumerate() {
            let (tx, ty) = j.key;
            let gl = grain_layers.get(i).copied().unwrap_or(0xffff_ffff);
            let vals = [tx as u32, ty as u32, ranges[i].0, ranges[i].1, slots[i], view.get(i).copied().unwrap_or(false) as u32, gl, 0u32];
            for x in vals {
                job_data.extend_from_slice(&x.to_le_bytes());
            }
        }
        let sum_bytes = n as u64 * 32;
        if !self.limits_ok(&[dab_data.len() as u64, job_data.len() as u64, sum_bytes]) {
            return false;
        }
        use wgpu::util::DeviceExt;
        let dab_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_dabs"), contents: &dab_data, usage: wgpu::BufferUsages::STORAGE });
        let job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_jobs"), contents: &job_data, usage: wgpu::BufferUsages::STORAGE });
        let zero = vec![0u8; sum_bytes as usize];
        let sum_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_sums"), contents: &zero, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_vram_sample"),
            layout: &self.sample_pipeline().get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: job_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: v.paint.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: v.view.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: sum_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&tv) },
                wgpu::BindGroupEntry { binding: 6, resource: ready.buf.as_entire_binding() },
            ],
        });
        let Some(data) = self.run(self.sample_pipeline(), &bind, &[(&sum_buf, sum_bytes)], sum_bytes, n as u32) else { return false };
        for i in 0..n {
            let w = |o: usize| u32::from_le_bytes(data[i * 32 + o..i * 32 + o + 4].try_into().unwrap());
            sums.push([w(0), w(4), w(8), w(12)]);
            counts.push(w(16));
        }
        true
    }

    pub fn vram_lay(&self, dabs: &[TipDab], jobs: &mut [VramJob], paint: [f64; 4], preserve: bool) -> bool {
        self.vram_lay_impl(dabs, jobs, paint, preserve, false, true)
    }

    /// Узорный штрих без смешивания: каждый отпечаток кладёт свой образец в слой
    /// (`paint` уже инициализирован исходными плитками), предпросмотр читает `paint`.
    /// Без ожидания результата: кадр показывает готовые плитки прямо из видеопамяти.
    pub fn vram_pattern_lay(&self, dabs: &[TipDab], jobs: &mut [VramJob], preserve: bool) -> bool {
        self.vram_lay_impl(dabs, jobs, [1.0; 4], preserve, true, false)
    }

    fn vram_lay_impl(&self, dabs: &[TipDab], jobs: &mut [VramJob], paint: [f64; 4], preserve: bool, preview_paint: bool, wait: bool) -> bool {
        let n = jobs.len();
        if n == 0 || dabs.is_empty() {
            return true;
        }
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        if preview_paint {
            v.preview_is_paint = true;
        }
        let mut flat: Vec<TipDab> = Vec::new();
        let mut slots = Vec::with_capacity(n);
        let mut ranges: Vec<(u32, u32)> = Vec::with_capacity(n);
        for j in jobs.iter() {
            let Some(s) = v.slots.get(&j.key) else { return false };
            slots.push(*s);
            let first = flat.len() as u32;
            for &i in &j.dabs {
                flat.push(dabs[i].clone());
            }
            ranges.push((first, j.dabs.len() as u32));
        }
        let Some((_tex, tv, layers)) = self.upload_stamps(&flat) else { return false };
        let keys: Vec<Key> = jobs.iter().map(|j| j.key).collect();
        let ready = self.grain_ready(&flat, &keys);
        let grain_layers: Vec<u32> = (0..keys.len() as u32).map(|i| ready.layer(i)).collect();
        let mut job_data = Vec::with_capacity(n * 32);
        for (i, j) in jobs.iter().enumerate() {
            let gl = grain_layers.get(i).copied().unwrap_or(0xffff_ffff);
            for x in [j.key.0 as u32, j.key.1 as u32, ranges[i].0, ranges[i].1, slots[i], 0u32, 0u32, gl] {
                job_data.extend_from_slice(&x.to_le_bytes());
            }
        }
        let dab_data = Self::dab_bytes_profiles(&flat, &layers).0;
        let hit_bytes = (n * 4) as u64;
        if !self.limits_ok(&[dab_data.len() as u64, job_data.len() as u64, hit_bytes]) {
            return false;
        }
        use wgpu::util::DeviceExt;
        let dab_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_dabs"), contents: &dab_data, usage: wgpu::BufferUsages::STORAGE });
        let job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_jobs"), contents: &job_data, usage: wgpu::BufferUsages::STORAGE });
        let cov_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_cov0"), contents: &[0u8; 4], usage: wgpu::BufferUsages::STORAGE });
        let hit_zero = vec![0u8; (n * 4) as usize];
        let hit_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_hits"), contents: &hit_zero, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
        let mut par = Vec::with_capacity(64);
        for p in paint {
            par.extend_from_slice(&(p as f32).to_le_bytes());
        }
        for f in [preserve as u32, 1u32, 0u32, 0u32] {
            par.extend_from_slice(&f.to_le_bytes());
        }
        let (pat_g, pat_po, pat_pf) = self.pattern_lock();
        Self::push_pattern_uniform(&mut par, pat_po, pat_pf);
        let par_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_par"), contents: &par, usage: wgpu::BufferUsages::UNIFORM });
        let sel_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_sel"), contents: &[0u8; 4], usage: wgpu::BufferUsages::STORAGE });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_vram_lay"),
            layout: &self.lay_pipeline().get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: job_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: v.paint.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: cov_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: hit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&tv) },
                wgpu::BindGroupEntry { binding: 6, resource: par_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: sel_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 10, resource: ready.buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(pat_g.view.as_ref().unwrap()) },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::Sampler(pat_g.sampler.as_ref().unwrap()) },
            ],
        });
        if wait {
            let Some(data) = self.run(self.lay_pipeline(), &bind, &[(&hit_buf, hit_bytes)], hit_bytes, n as u32) else { return false };
            for (i, j) in jobs.iter_mut().enumerate() {
                j.hit = u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap()) != 0;
            }
        } else {
            let mut enc = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(self.lay_pipeline());
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups(n as u32, 8, 8);
            }
            self.queue.submit(Some(enc.finish()));
        }
        true
    }

    pub fn vram_preview(&self, jobs: &mut [VramJob], wet: paint_core::tip_gpu::VramWet) -> bool {
        let n = jobs.len();
        if n == 0 {
            return true;
        }
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        v.preview_is_paint = false;
        let mut job_data = Vec::with_capacity(n * 64);
        let mut slots = Vec::with_capacity(n);
        for j in jobs.iter() {
            let (tx, ty) = j.key;
            let Some(slot) = v.slots.get(&j.key).copied() else { return false };
            slots.push(slot);
            for x in [tx as u32, ty as u32, slot, 0u32] {
                job_data.extend_from_slice(&x.to_le_bytes());
            }
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let s = v.cov_slots.get(&(tx + dx, ty + dy)).copied().unwrap_or(u32::MAX);
                    job_data.extend_from_slice(&s.to_le_bytes());
                }
                job_data.extend_from_slice(&0u32.to_le_bytes());
            }
        }
        let hit_bytes = (n * 4) as u64;
        if !self.limits_ok(&[job_data.len() as u64, hit_bytes]) {
            return false;
        }
        use wgpu::util::DeviceExt;
        let job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_pjobs"), contents: &job_data, usage: wgpu::BufferUsages::STORAGE });
        let hit_zero = vec![0u8; (n * 4) as usize];
        let hit_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_phits"), contents: &hit_zero, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
        let mut par = Vec::with_capacity(32);
        for f in [wet.wet01, wet.darken, wet.saturation, 0.0f32] {
            par.extend_from_slice(&f.to_le_bytes());
        }
        for f in [wet.edge_d.max(0) as u32, 0u32, 0u32, 0u32] {
            par.extend_from_slice(&f.to_le_bytes());
        }
        let par_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_vram_ppar"), contents: &par, usage: wgpu::BufferUsages::UNIFORM });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_vram_preview"),
            layout: &self.preview_pipeline().get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: job_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: v.paint.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: v.base.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: v.view.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: hit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: v.cov.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: v.pooled.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: par_buf.as_entire_binding() },
            ],
        });
        let Some(data) = self.run(self.preview_pipeline(), &bind, &[(&hit_buf, hit_bytes)], hit_bytes, n as u32) else { return false };
        for (i, j) in jobs.iter_mut().enumerate() {
            j.hit = u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap()) != 0;
        }
        true
    }

    fn mix_pipeline(&self) -> &wgpu::ComputePipeline {
        self.mix_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_tip_mix"),
                source: wgpu::ShaderSource::Wgsl(MIX_SHADER.into()),
            });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("gpu_tip_mix"),
                layout: None,
                module: &module,
                entry_point: "mix_main",
                compilation_options: Default::default(),
                cache: None,
            })
        })
    }

    fn fused_mix_pipeline(&self) -> &FusedMixPipe {
        self.fused_mix_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_tip_fused_mix"),
                source: wgpu::ShaderSource::Wgsl(dualize_shader(FUSED_MIX_SHADER.into()).into()),
            });
            let storage = |binding: u32, read_only: bool, dynamic: bool| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only },
                    has_dynamic_offset: dynamic,
                    min_binding_size: None,
                },
                count: None,
            };
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_tip_fused_mix_layout"),
                entries: &[
                    storage(0, true, false),
                    storage(1, false, false),
                    storage(2, false, false),
                    storage(3, false, false),
                    storage(4, true, false),
                    wgpu::BindGroupLayoutEntry {
                        binding: 5,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 6,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Uint,
                            view_dimension: wgpu::TextureViewDimension::D2Array,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 7,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: true,
                            min_binding_size: wgpu::BufferSize::new(16),
                        },
                        count: None,
                    },
                    storage(8, true, false),
                    storage(9, true, false),
                    storage(10, false, false),
                    tex2d_entry(11),
                    sampler_entry(12),
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("gpu_tip_fused_mix_pl"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            let mk = |label: &str, entry: &str| {
                self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(label),
                    layout: Some(&pl),
                    module: &module,
                    entry_point: entry,
                    compilation_options: Default::default(),
                    cache: None,
                })
            };
            FusedMixPipe {
                layout,
                sample: mk("gpu_tip_fused_sample", "sample_main"),
                mix: mk("gpu_tip_fused_mix_upd", "mix_update"),
                lay: mk("gpu_tip_fused_lay", "lay_main"),
                seq: mk("gpu_tip_fused_seq", "seq_main"),
            }
        })
    }

    fn chain_lay_pipeline(&self) -> &wgpu::ComputePipeline {
        self.chain_lay_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpu_tip_chain_lay"),
                source: wgpu::ShaderSource::Wgsl(dualize_shader(chain_lay_shader().into()).into()),
            });
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gpu_tip_chain_lay"),
                entries: &[
                    storage(0, true),
                    storage(1, true),
                    storage(2, false),
                    storage(3, false),
                    storage(4, false),
                    wgpu::BindGroupLayoutEntry {
                        binding: 5,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Uint,
                            view_dimension: wgpu::TextureViewDimension::D2Array,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 6,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    storage(7, true),
                    wgpu::BindGroupLayoutEntry {
                        binding: 8,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    storage(9, true),
                    storage(10, true),
                    tex2d_entry(11),
                    sampler_entry(12),
                ],
            });
            let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("gpu_tip_chain_lay"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("gpu_tip_chain_lay"),
                layout: Some(&pl),
                module: &module,
                entry_point: "lay_main",
                compilation_options: Default::default(),
                cache: None,
            })
        })
    }
    /// Один шаг пачки целиком на видеокарте, без ожидания процессора: выборка → смеситель →
    /// наложение → предпросмотр кромки. Результаты (отметки попаданий, краска) забирает
    /// `vram_poll_hits` в конце вызова штриха.
    /// Обычная (несмешивающая) кисть с влажным краем: по готовой карте покрытия
    /// считает итоговые плитки в `view` на видеокарте.
    pub fn vram_wet_plain(&self, keys: &[Key], preserve: bool, rgb: [u8; 3], wet: paint_core::tip_gpu::VramWet, erase: bool, effect: Option<paint_core::blend::BlendMode>) -> bool {
        let n = keys.len();
        if n == 0 {
            return true;
        }
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        v.preview_is_paint = false;
        let pipe = self.wet_plain_pipeline.get_or_init(|| {
                let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("gpu_tip_wet_plain_shader"),
                    source: wgpu::ShaderSource::Wgsl(WET_PLAIN_SHADER.into()),
                });
                let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("gpu_tip_wet_plain"),
                    entries: &[
                        storage(0, true),
                        storage(1, true),
                        storage(2, false),
                        storage(3, false),
                        storage(4, true),
                        storage(5, true),
                        wgpu::BindGroupLayoutEntry {
                            binding: 6,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: None,
                            },
                            count: None,
                        },
                        tex2d_entry(7),
                        sampler_entry(8),
                        storage(9, true),
                    ],
                });
                let pl = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("gpu_tip_wet_plain"),
                    bind_group_layouts: &[&layout],
                    push_constant_ranges: &[],
                });
                self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("gpu_tip_wet_plain"),
                    layout: Some(&pl),
                    module: &module,
                    entry_point: "wet_plain_main",
                    compilation_options: Default::default(),
                    cache: None,
                })
            });
        let mut job_data = Vec::with_capacity(n * 64);
        for k in keys.iter() {
            let Some(slot) = v.slots.get(k).copied() else { return false };
            for x in [k.0 as u32, k.1 as u32, slot, 0u32] {
                job_data.extend_from_slice(&x.to_le_bytes());
            }
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let s = v.cov_slots.get(&(k.0 + dx, k.1 + dy)).copied().unwrap_or(u32::MAX);
                    job_data.extend_from_slice(&s.to_le_bytes());
                }
                job_data.extend_from_slice(&0u32.to_le_bytes());
            }
        }
        let hit_zero = vec![0u8; (n * 4).max(4)];
        let mut par = Vec::with_capacity(64);
        for f in [wet.wet01, wet.darken, wet.saturation, 0.0f32] {
            par.extend_from_slice(&f.to_le_bytes());
        }
        let packed = rgb[0] as u32 | ((rgb[1] as u32) << 8) | ((rgb[2] as u32) << 16);
        let mode = effect.filter(|_| !erase).map(|m| m.index() + 1).unwrap_or(0);
        let flags = (erase as u32) | (mode << 8);
        for x in [wet.edge_d.max(0) as u32, preserve as u32, packed, flags] {
            par.extend_from_slice(&x.to_le_bytes());
        }
        let (pat_g, pat_po, pat_pf) = self.pattern_lock();
        Self::push_pattern_uniform(&mut par, pat_po, pat_pf);
        use wgpu::util::DeviceExt;
        let job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_wet_plain_jobs"), contents: &job_data, usage: wgpu::BufferUsages::STORAGE });
        let hit_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_wet_plain_hits"), contents: &hit_zero, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
        let par_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_wet_plain_par"), contents: &par, usage: wgpu::BufferUsages::UNIFORM });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_wet_plain_bind"),
            layout: &pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: job_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: v.base.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: v.view.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: hit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: v.cov.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: v.pooled.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: par_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(pat_g.view.as_ref().unwrap()) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(pat_g.sampler.as_ref().unwrap()) },
                wgpu::BindGroupEntry { binding: 9, resource: v.paint.as_entire_binding() },
            ],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(n as u32, 8, 8);
        }
        let t_ws = std::time::Instant::now();
        self.queue.submit(Some(enc.finish()));
        if std::env::var_os("PAINT_VRAM_TIME").is_some() { eprintln!("wet_plain submit n={} {:.2} ms", n, t_ws.elapsed().as_secs_f64() * 1000.0); }
        v.pending.push(VramPending { lay: hit_buf, prev: None, lay_n: n, prev_n: 0, keys: keys.to_vec() });
        true
    }
    pub fn vram_step(&self, dabs: &[TipDab], sample_jobs: &[VramJob], jobs: &[VramJob], pkeys: &[Key], sample_view: &[bool], mix: paint_core::tip_gpu::VramMix, wet: Option<paint_core::tip_gpu::VramWet>, preserve: bool, blur: Option<&paint_core::tip_gpu::VramBlur>, do_lay: bool) -> bool {
        let ns = sample_jobs.len();
        let n = jobs.len();
        if dabs.is_empty() {
            return true;
        }
        // Чистое «Размытие» (blur_only без влажного края): выборка среднего цвета и смеситель
        // не нужны — краска не кладётся. Пустой список sample_jobs отключает их проходы.
        let do_sample = ns > 0;
        if !do_sample && !do_lay && blur.is_none() {
            return true;
        }
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        v.preview_is_paint = pkeys.is_empty();
        let mut flat: Vec<TipDab> = Vec::new();
        let mut s_ranges: Vec<(Key, u32, u32, u32, u32)> = Vec::with_capacity(ns);
        if do_sample {
            for (ji, j) in sample_jobs.iter().enumerate() {
                let Some(s) = v.slots.get(&j.key) else { return false };
                let first = flat.len() as u32;
                for &i in &j.dabs {
                    flat.push(dabs[i].clone());
                }
                let sv = sample_view.get(ji).copied().unwrap_or(false) as u32;
                s_ranges.push((j.key, first, j.dabs.len() as u32, *s, sv));
            }
        }
        let mut l_ranges: Vec<(Key, u32, u32, u32)> = Vec::with_capacity(n);
        for j in jobs.iter() {
            let Some(s) = v.slots.get(&j.key) else { return false };
            let first = flat.len() as u32;
            for &i in &j.dabs {
                flat.push(dabs[i].clone());
            }
            l_ranges.push((j.key, first, j.dabs.len() as u32, *s));
        }
        let Some((_tex, tv, layers)) = self.upload_stamps(&flat) else { return false };
        let mut all_keys: Vec<Key> = Vec::with_capacity(ns + n);
        all_keys.extend(s_ranges.iter().map(|r| r.0));
        all_keys.extend(l_ranges.iter().map(|r| r.0));
        let ready = self.grain_ready(&flat, &all_keys);
        let mut sample_job_data = Vec::with_capacity(ns * 32);
        for (ji, (key, first, count, s, sv)) in s_ranges.iter().enumerate() {
            let gl = ready.layer(ji as u32);
            for x in [key.0 as u32, key.1 as u32, *first, *count, *s, *sv, gl, 0u32] {
                sample_job_data.extend_from_slice(&x.to_le_bytes());
            }
        }
        let mut job_data = Vec::with_capacity(n * 32);
        for (ji, (key, first, count, s)) in l_ranges.iter().enumerate() {
            let gl = ready.layer((ns + ji) as u32);
            for x in [key.0 as u32, key.1 as u32, *first, *count, *s, 0u32, 0u32, gl] {
                job_data.extend_from_slice(&x.to_le_bytes());
            }
        }
        let dab_data = Self::dab_bytes_profiles(&flat, &layers).0;
        let sums_zero = vec![0u8; ns * 32];
        let lay_hit_zero = vec![0u8; (n * 4).max(4)];
        // первые 16 байт: n, blend, dilution, keep
        let mut mp = Vec::with_capacity(48);
        for f in [1.0f32, mix.blend, mix.dilution, mix.keep] {
            mp.extend_from_slice(&f.to_le_bytes());
        }
        for f in mix.brush {
            mp.extend_from_slice(&f.to_le_bytes());
        }
        mp.extend_from_slice(&(n as u32).to_le_bytes());
        mp.extend_from_slice(&[0u8; 12]);
        let do_lay_pass = do_lay && n > 0;
        let (pat_g, pat_po, pat_pf) = self.pattern_lock();
        let mut par = Vec::with_capacity(64);
        if do_lay_pass {
            par.extend_from_slice(&[0u8; 16]);
            for f in [preserve as u32, 1u32, 0u32, 0u32] {
                par.extend_from_slice(&f.to_le_bytes());
            }
            Self::push_pattern_uniform(&mut par, pat_po, pat_pf);
        }
        let pn = if wet.is_some() { pkeys.len() } else { 0 };
        let mut pjob_data = Vec::with_capacity(pn * 64);
        let mut ppar = Vec::with_capacity(32);
        if let Some(w) = wet {
            for k in pkeys.iter() {
                let (tx, ty) = *k;
                let Some(slot) = v.slots.get(k).copied() else { return false };
                for x in [tx as u32, ty as u32, slot, 0u32] {
                    pjob_data.extend_from_slice(&x.to_le_bytes());
                }
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let s = v.cov_slots.get(&(tx + dx, ty + dy)).copied().unwrap_or(u32::MAX);
                        pjob_data.extend_from_slice(&s.to_le_bytes());
                    }
                    pjob_data.extend_from_slice(&0u32.to_le_bytes());
                }
            }
            for f in [w.wet01, w.darken, w.saturation, 0.0f32] {
                ppar.extend_from_slice(&f.to_le_bytes());
            }
            for f in [w.edge_d.max(0) as u32, 0u32, 0u32, 0u32] {
                ppar.extend_from_slice(&f.to_le_bytes());
            }
        }
        let total_dyn = dab_data.len() as u64 + sample_job_data.len() as u64 + job_data.len() as u64 + sums_zero.len() as u64 + lay_hit_zero.len() as u64 + pjob_data.len() as u64 + pn.max(1) as u64 * 4;
        if !self.limits_ok(&[total_dyn, pjob_data.len().max(4) as u64, (pn.max(1) * 4) as u64]) {
            return false;
        }
        use wgpu::util::DeviceExt;
        let dab_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_dabs"), contents: &dab_data, usage: wgpu::BufferUsages::STORAGE });
        let job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_jobs"), contents: &job_data, usage: wgpu::BufferUsages::STORAGE });
        let lay_hit_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_layhits"), contents: &lay_hit_zero, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
        let sample_bind = do_sample.then(|| {
            let sample_job_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_sjobs"), contents: &sample_job_data, usage: wgpu::BufferUsages::STORAGE });
            let sums_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_sums"), contents: &sums_zero, usage: wgpu::BufferUsages::STORAGE });
            let mixpar_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_mixpar"), contents: &mp, usage: wgpu::BufferUsages::UNIFORM });
            let sample_bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_chain_sample"),
                layout: &self.sample_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: sample_job_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: v.paint.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: v.view.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: sums_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&tv) },
                    wgpu::BindGroupEntry { binding: 6, resource: ready.buf.as_entire_binding() },
                ],
            });
            let mix_bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_chain_mix"),
                layout: &self.mix_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: sums_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: v.mix_state.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: mixpar_buf.as_entire_binding() },
                ],
            });
            (sample_job_buf, sums_buf, mixpar_buf, sample_bind, mix_bind)
        });
        let lay_bind = do_lay_pass.then(|| {
            let cov_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_cov0"), contents: &[0u8; 4], usage: wgpu::BufferUsages::STORAGE });
            let par_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_laypar"), contents: &par, usage: wgpu::BufferUsages::UNIFORM });
            let sel_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_sel"), contents: &[0u8; 4], usage: wgpu::BufferUsages::STORAGE });
            let lay_bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_chain_lay"),
                layout: &self.chain_lay_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: job_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: v.paint.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: cov_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: lay_hit_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&tv) },
                    wgpu::BindGroupEntry { binding: 6, resource: par_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: sel_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    wgpu::BindGroupEntry { binding: 9, resource: v.mix_state.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 10, resource: ready.buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(pat_g.view.as_ref().unwrap()) },
                    wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::Sampler(pat_g.sampler.as_ref().unwrap()) },
                ],
            });
            (cov_buf, par_buf, sel_buf, lay_bind)
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        if let Some((_, _, _, sample_bind, mix_bind)) = &sample_bind {
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(self.sample_pipeline());
                pass.set_bind_group(0, sample_bind, &[]);
                pass.dispatch_workgroups(ns as u32, 8, 8);
            }
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(self.mix_pipeline());
                pass.set_bind_group(0, mix_bind, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
        }
        if let Some(bl) = blur {
            if !self.encode_blur(&mut enc, v, bl, &dab_buf, &job_buf, &tv, &lay_hit_buf, &ready.buf, 0, n as u32) {
                return false;
            }
        }
        if let Some((_, _, _, lay_bind)) = &lay_bind {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(self.chain_lay_pipeline());
            pass.set_bind_group(0, lay_bind, &[]);
            pass.dispatch_workgroups(n as u32, 8, 8);
        }
        let mut prev_hit: Option<wgpu::Buffer> = None;
        if pn > 0 {
            let pjob_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_pjobs"), contents: &pjob_data, usage: wgpu::BufferUsages::STORAGE });
            let phit_zero = vec![0u8; pn * 4];
            let phit_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_phits"), contents: &phit_zero, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
            let ppar_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_chain_ppar"), contents: &ppar, usage: wgpu::BufferUsages::UNIFORM });
            let pbind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_chain_preview"),
                layout: &self.preview_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: pjob_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: v.paint.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: v.base.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: v.view.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: phit_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: v.cov.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: v.pooled.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: ppar_buf.as_entire_binding() },
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(self.preview_pipeline());
            pass.set_bind_group(0, &pbind, &[]);
            pass.dispatch_workgroups(pn as u32, 8, 8);
            drop(pass);
            prev_hit = Some(phit_buf);
        }
        self.queue.submit(Some(enc.finish()));
        v.pending.push(VramPending {
            lay: lay_hit_buf,
            prev: prev_hit,
            lay_n: n,
            prev_n: pn,
            keys: jobs.iter().map(|j| j.key).collect(),
        });
        true
    }

    /// Цепочка одиночных отпечатков за один залп: один рабочий блок последовательно
    /// проходит все отпечатки (выборка среднего → смеситель → наложение).
    pub fn vram_step_fused(&self, dabs: &[TipDab], tiles_meta: &[[u32; 4]], keys: &[Key], batches: &[[u32; 4]], stages: &[[f32; 4]], brush: [f32; 4], preserve: bool) -> bool {
        let nd = dabs.len();
        if nd == 0 || tiles_meta.len() != keys.len() || keys.is_empty() || batches.is_empty() || batches.len() != stages.len() {
            return false;
        }
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        let layers = vec![0u32; nd];
        let Some((_tex, tv, _layers)) = self.upload_stamps(dabs) else { return false };
        let dab_data = Self::dab_bytes_profiles(dabs, &layers).0;
        let mut tile_bytes = Vec::with_capacity(tiles_meta.len() * 16);
        for e in tiles_meta {
            for x in *e {
                tile_bytes.extend_from_slice(&x.to_le_bytes());
            }
        }
        let mut batch_bytes = Vec::with_capacity(batches.len() * 16);
        for e in batches {
            for x in *e {
                batch_bytes.extend_from_slice(&x.to_le_bytes());
            }
        }
        let mut stage_bytes = Vec::with_capacity(stages.len() * 16);
        for e in stages {
            for x in *e {
                stage_bytes.extend_from_slice(&x.to_le_bytes());
            }
        }
        let mut fp = Vec::with_capacity(64);
        for f in brush {
            fp.extend_from_slice(&f.to_le_bytes());
        }
        for x in [batches.len() as u32, preserve as u32, tiles_meta.len() as u32, 0u32] {
            fp.extend_from_slice(&x.to_le_bytes());
        }
        let (pat_g, pat_po, pat_pf) = self.pattern_lock();
        Self::push_pattern_uniform(&mut fp, pat_po, pat_pf);
        let lim = self.device.limits();
        let salign = (lim.min_storage_buffer_offset_alignment as usize).max(16);
        let ualign = (lim.min_uniform_buffer_offset_alignment as usize).max(64);
        let rup = |x: usize| (x + salign - 1) / salign * salign;
        let off_tiles = rup(dab_data.len());
        let off_batches = rup(off_tiles + tile_bytes.len());
        let off_stages = rup(off_batches + batch_bytes.len());
        let data_total = off_stages + stage_bytes.len();
        let mut data_bytes = vec![0u8; data_total];
        data_bytes[..dab_data.len()].copy_from_slice(&dab_data);
        data_bytes[off_tiles..off_tiles + tile_bytes.len()].copy_from_slice(&tile_bytes);
        data_bytes[off_batches..off_batches + batch_bytes.len()].copy_from_slice(&batch_bytes);
        data_bytes[off_stages..off_stages + stage_bytes.len()].copy_from_slice(&stage_bytes);
        let ub_total = (batches.len() + 1) * ualign;
        let mut ub = vec![0u8; ub_total];
        ub[..64].copy_from_slice(&fp);
        for bi in 0..batches.len() {
            let at = (bi + 1) * ualign;
            ub[at..at + 4].copy_from_slice(&(bi as u32).to_le_bytes());
        }
        let hit_bytes = keys.len() * 4;
        let sum_off = rup(hit_bytes);
        let rw_total = sum_off + batches.len() * 32;
        let rw = vec![0u8; rw_total];
        let dyn_total = data_bytes.len() as u64 + ub.len() as u64 + rw.len() as u64;
        if !self.limits_ok(&[dyn_total]) {
            return false;
        }
        use wgpu::util::DeviceExt;
        let data_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_fused_data"), contents: &data_bytes, usage: wgpu::BufferUsages::STORAGE });
        let uni_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_fused_uni"), contents: &ub, usage: wgpu::BufferUsages::UNIFORM });
        let rw_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_fused_rw"), contents: &rw, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
        let pipe = self.fused_mix_pipeline();
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_tip_fused"),
            layout: &pipe.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &data_buf, offset: 0, size: wgpu::BufferSize::new(dab_data.len() as u64) }) },
                wgpu::BindGroupEntry { binding: 1, resource: v.paint.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: v.mix_state.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &rw_buf, offset: 0, size: wgpu::BufferSize::new(hit_bytes as u64) }) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &data_buf, offset: off_tiles as u64, size: wgpu::BufferSize::new(tile_bytes.len() as u64) }) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &uni_buf, offset: 0, size: wgpu::BufferSize::new(64) }) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&tv) },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &uni_buf, offset: 0, size: wgpu::BufferSize::new(16) }) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &data_buf, offset: off_batches as u64, size: wgpu::BufferSize::new(batch_bytes.len() as u64) }) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &data_buf, offset: off_stages as u64, size: wgpu::BufferSize::new(stage_bytes.len() as u64) }) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &rw_buf, offset: sum_off as u64, size: wgpu::BufferSize::new((batches.len() * 32) as u64) }) },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(pat_g.view.as_ref().unwrap()) },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::Sampler(pat_g.sampler.as_ref().unwrap()) },
            ],
        });
        if keys.len() <= 16 && keys.len() * batches.len() <= 2048 {
            let mut enc = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&pipe.seq);
                pass.set_bind_group(0, &bind, &[0]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            self.queue.submit(Some(enc.finish()));
            v.pending.push(VramPending {
                lay: rw_buf,
                prev: None,
                lay_n: keys.len(),
                prev_n: 0,
                keys: keys.to_vec(),
            });
            v.preview_is_paint = true;
            return true;
        }
        let mut enc = self.device.create_command_encoder(&Default::default());
        let tiles_n = keys.len() as u32;
        for bi in 0..batches.len() {
            let off = ((bi + 1) * ualign) as u32;
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&pipe.sample);
                pass.set_bind_group(0, &bind, &[off]);
                pass.dispatch_workgroups(tiles_n * 16, 1, 1);
            }
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&pipe.mix);
                pass.set_bind_group(0, &bind, &[off]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&pipe.lay);
                pass.set_bind_group(0, &bind, &[off]);
                pass.dispatch_workgroups(tiles_n * 16, 1, 1);
            }
        }
        self.queue.submit(Some(enc.finish()));
        v.pending.push(VramPending {
            lay: rw_buf,
            prev: None,
            lay_n: keys.len(),
            prev_n: 0,
            keys: keys.to_vec(),
        });
        v.preview_is_paint = true;
        true
    }

                /// Слоты видеопамяти для плиток `keys` (по порядку).
    pub fn vram_slots(&self, keys: &[Key]) -> Option<Vec<u32>> {
        let guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let v = guard.as_ref()?;
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            out.push(*v.slots.get(k)?);
        }
        Some(out)
    }

    /// Шаг «小p»: перенос запаса по отпечаткам и цвет кисти (последовательно), плюс
    /// необязательное размытие перед ними и предпросмотр влажного края после.
    #[allow(clippy::too_many_arguments)]
    pub fn vram_xiaop_step(
        &self,
        dabs: &[TipDab],
        par: &[paint_core::tip_gpu::VramXiaopDab],
        init: Option<paint_core::tip_gpu::VramXiaopInit>,
        blur: Option<&paint_core::tip_gpu::VramBlur>,
        jobs: &[VramJob],
        pkeys: &[Key],
        wet: Option<paint_core::tip_gpu::VramWet>,
        preserve: bool,
    ) -> bool {
        use wgpu::util::DeviceExt;
        let t_xs = std::time::Instant::now();
        let nd = dabs.len();
        if nd == 0 || par.len() != nd {
            return false;
        }
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        let Some((_tex, tv, layers)) = self.upload_stamps(dabs) else { return false };
        let xkeys: Vec<Key> = jobs.iter().map(|j| j.key).collect();
        let xready = self.grain_ready(dabs, &xkeys);
        let xlayer_of: HashMap<Key, u32> = xkeys.iter().enumerate().map(|(i, k)| (*k, xready.layer(i as u32))).collect();
        let dab_data = Self::dab_bytes_profiles(dabs, &layers).0;
        let side = init.map(|i| i.side).unwrap_or_else(|| par[0].side);
        if side == 0 || side > 6000 {
            return false;
        }
        let cells = side as u64 * side as u64;
        if !self.xiaop_carry_buf(v, cells.min(u32::MAX as u64) as u32) {
            return false;
        }
        // Общие задания: сначала (если окно свежее) плитки окна, затем задания каждого
        // отпечатка подряд — по ним шейдер `dab_main` обходит свои плитки.
        let mut job_words: Vec<u32> = Vec::new();
        let mut init_n = 0usize;
        if let Some(ini) = init {
            let tx0 = ini.wx0.div_euclid(paint_core::tile::TILE);
            let tx1 = (ini.wx0 + ini.side as i32 - 1).div_euclid(paint_core::tile::TILE);
            let ty0 = ini.wy0.div_euclid(paint_core::tile::TILE);
            let ty1 = (ini.wy0 + ini.side as i32 - 1).div_euclid(paint_core::tile::TILE);
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    if let Some(slot) = v.slots.get(&(tx, ty)).copied() {
                        job_words.extend_from_slice(&[slot, tx as u32, ty as u32, 0]);
                        init_n += 1;
                    }
                }
            }
        }
        let mut per: Vec<Vec<[u32; 4]>> = (0..nd).map(|_| Vec::new()).collect();
        for j in jobs.iter() {
            let Some(slot) = v.slots.get(&j.key).copied() else { return false };
            let (tx, ty) = j.key;
            for &di in &j.dabs {
                if di >= nd {
                    return false;
                }
                let gl = xlayer_of.get(&j.key).copied().unwrap_or(0xffff_ffff);
                per[di].push([slot, tx as u32, ty as u32, gl]);
            }
        }
        let mut ranges: Vec<(u32, u32)> = Vec::with_capacity(nd);
        let mut base = init_n as u32;
        for list in per.iter() {
            let cnt = list.len() as u32;
            ranges.push((base, cnt));
            for e in list {
                job_words.extend_from_slice(e);
            }
            base += cnt;
        }
        if job_words.is_empty() {
            job_words.extend_from_slice(&[0, 0, 0, 0]);
        }
        let job_bytes = u32_bytes(&job_words);
        let dirty_size = v.cap.max(1) as u64 * 4;
        let dirty_zero = vec![0u8; dirty_size as usize];
        let pn = if wet.is_some() { pkeys.len() } else { 0 };
        let mut pjob_data = Vec::with_capacity(pn * 64);
        let mut ppar = Vec::with_capacity(32);
        if let Some(w) = wet {
            for k in pkeys.iter() {
                let (tx, ty) = *k;
                let Some(slot) = v.slots.get(k).copied() else { return false };
                for x in [tx as u32, ty as u32, slot, 0u32] {
                    pjob_data.extend_from_slice(&x.to_le_bytes());
                }
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let s = v.cov_slots.get(&(tx + dx, ty + dy)).copied().unwrap_or(u32::MAX);
                        pjob_data.extend_from_slice(&s.to_le_bytes());
                    }
                    pjob_data.extend_from_slice(&0u32.to_le_bytes());
                }
            }
            for f in [w.wet01, w.darken, w.saturation, 0.0f32] {
                ppar.extend_from_slice(&f.to_le_bytes());
            }
            for f in [w.edge_d.max(0) as u32, 0u32, 0u32, 0u32] {
                ppar.extend_from_slice(&f.to_le_bytes());
            }
        }
        // Размытие «小p»: своя раскладка заданий укладки (плоский список отпечатков на плитку).
        let mut blur_all: Option<(wgpu::Buffer, wgpu::Buffer, Arc<wgpu::Texture>, Arc<wgpu::TextureView>, u32)> = None;
        if let Some(bl) = blur {
            if !jobs.is_empty() {
                let mut flat: Vec<TipDab> = Vec::new();
                let mut bj: Vec<u8> = Vec::with_capacity(jobs.len() * 32);
                for j in jobs.iter() {
                    let Some(s) = v.slots.get(&j.key).copied() else { return false };
                    let first = flat.len() as u32;
                    for &i in &j.dabs {
                        if i >= nd {
                            return false;
                        }
                        flat.push(dabs[i].clone());
                    }
                    for x in [j.key.0 as u32, j.key.1 as u32, first, j.dabs.len() as u32, s, 0, 0, xlayer_of.get(&j.key).copied().unwrap_or(0xffff_ffff)] {
                        bj.extend_from_slice(&x.to_le_bytes());
                    }
                }
                if flat.is_empty() {
                    return false;
                }
                let Some((t2, tv2, layers2)) = self.upload_stamps(&flat) else { return false };
                let bdab_data = Self::dab_bytes_profiles(&flat, &layers2).0;
                let bdab_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xdabs"), contents: &bdab_data, usage: wgpu::BufferUsages::STORAGE });
                let bjob_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xjobs"), contents: &bj, usage: wgpu::BufferUsages::STORAGE });
                blur_all = Some((bdab_buf, bjob_buf, t2, tv2, jobs.len() as u32));
            }
        }
        let total_dyn = dab_data.len() as u64 + job_bytes.len() as u64 + cells * 16 + pjob_data.len() as u64 + pn.max(1) as u64 * 4 + dirty_size;
        if !self.limits_ok(&[total_dyn, cells * 16, job_bytes.len() as u64]) {
            return false;
        }
        let dab_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xp_dabs"), contents: &dab_data, usage: wgpu::BufferUsages::STORAGE });
        let jobs_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xp_jobs"), contents: &job_bytes, usage: wgpu::BufferUsages::STORAGE });
        let dirty_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xp_dirty"), contents: &dirty_zero, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
        let mut enc = self.device.create_command_encoder(&Default::default());
        if let Some(ini) = init {
            if init_n > 0 {
                let carry = &v.xiaop_carry.as_ref().unwrap().0;
                enc.clear_buffer(carry, 0, Some(cells * 16));
                let mut p = Vec::with_capacity(16);
                for x in [ini.wx0, ini.wy0, ini.side as i32, 0] {
                    p.extend_from_slice(&x.to_le_bytes());
                }
                let par_b = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xp_ipar"), contents: &p, usage: wgpu::BufferUsages::UNIFORM });
                let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("gpu_tip_xp_init"),
                    layout: &self.xiaop_init_pipeline().get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: jobs_buf.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: v.paint.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 2, resource: carry.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 3, resource: par_b.as_entire_binding() },
                    ],
                });
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(self.xiaop_init_pipeline());
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups(init_n as u32, 8, 8);
            }
        }
        if let Some(bl) = blur {
            let Some((bdab_buf, bjob_buf, _t2, tv2, bn)) = blur_all.as_ref() else { return false };
            if !self.encode_blur(&mut enc, v, bl, bdab_buf, bjob_buf, tv2.as_ref(), &dirty_buf, &xready.buf, 1, *bn) {
                return false;
            }
        }
        let (pat_g, pat_po, pat_pf) = self.pattern_lock();
        for i in 0..nd {
            let (jbase, cnt) = ranges[i];
            if cnt == 0 {
                continue;
            }
            let d = &par[i];
            let mut p = Vec::with_capacity(96);
            for f in d.paint {
                p.extend_from_slice(&f.to_le_bytes());
            }
            for f in [d.strength, d.keep, d.colour, d.opacity] {
                p.extend_from_slice(&f.to_le_bytes());
            }
            for x in [d.wx0, d.wy0, d.side as i32, i as i32] {
                p.extend_from_slice(&x.to_le_bytes());
            }
            for x in [preserve as u32, jbase, 0u32, 0u32] {
                p.extend_from_slice(&x.to_le_bytes());
            }
            Self::push_pattern_uniform(&mut p, pat_po, pat_pf);
            let par_b = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xp_par"), contents: &p, usage: wgpu::BufferUsages::UNIFORM });
            let carry = &v.xiaop_carry.as_ref().unwrap().0;
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_xp_dab"),
                layout: &self.xiaop_dab_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: jobs_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: v.paint.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: carry.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: dirty_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&tv) },
                    wgpu::BindGroupEntry { binding: 6, resource: par_b.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: xready.buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(pat_g.view.as_ref().unwrap()) },
                    wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(pat_g.sampler.as_ref().unwrap()) },
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(self.xiaop_dab_pipeline());
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(cnt, 8, 8);
        }
        let mut prev_hit: Option<wgpu::Buffer> = None;
        if pn > 0 {
            let pjob_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xp_pjobs"), contents: &pjob_data, usage: wgpu::BufferUsages::STORAGE });
            let phit_zero = vec![0u8; pn * 4];
            let phit_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xp_phits"), contents: &phit_zero, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC });
            let ppar_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_xp_ppar"), contents: &ppar, usage: wgpu::BufferUsages::UNIFORM });
            let pbind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_xp_preview"),
                layout: &self.preview_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: pjob_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: v.paint.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: v.base.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: v.view.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: phit_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: v.cov.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: v.pooled.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: ppar_buf.as_entire_binding() },
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(self.preview_pipeline());
            pass.set_bind_group(0, &pbind, &[]);
            pass.dispatch_workgroups(pn as u32, 8, 8);
            drop(pass);
            prev_hit = Some(phit_buf);
        }
        self.queue.submit(Some(enc.finish()));
        if std::env::var_os("PAINT_VRAM_TIME").is_some() {
            eprintln!("xiaop_step nd={} jobs={} init={} blur={} submit={:.2} ms", nd, jobs.len(), init_n, blur.is_some(), t_xs.elapsed().as_secs_f64() * 1000.0);
        }
        v.pending.push(VramPending { lay: dirty_buf, prev: prev_hit, lay_n: v.cap as usize, prev_n: pn, keys: Vec::new() });
        true
    }

    pub fn vram_poll_xiaop(&self, out_dirty: &mut Vec<Key>, out_prev: &mut Vec<bool>) -> bool {
        let t_px = std::time::Instant::now();
        out_dirty.clear();
        out_prev.clear();
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return true };
        let pend = std::mem::take(&mut v.pending);
        if pend.is_empty() {
            return true;
        }
        let mut total: u64 = 32;
        for p in &pend {
            total += (p.lay_n + p.prev_n) as u64 * 4;
        }
        let read = self.ensure_read(&mut v.hits_read, total);
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&v.mix_state, 0, &read, 0, 32);
        let mut off = 32u64;
        for p in &pend {
            let lb = p.lay_n as u64 * 4;
            if lb > 0 {
                enc.copy_buffer_to_buffer(&p.lay, 0, &read, off, lb);
                off += lb;
            }
            if let Some(pb) = &p.prev {
                let pbts = p.prev_n as u64 * 4;
                enc.copy_buffer_to_buffer(pb, 0, &read, off, pbts);
                off += pbts;
            }
        }
        self.queue.submit(Some(enc.finish()));
        let slice = read.slice(..total);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res.is_ok());
        });
        self.device.poll(wgpu::Maintain::Wait);
        if !rx.recv_timeout(Duration::from_millis(3000)).unwrap_or(false) {
            read.unmap();
            return false;
        }
        let raw: Vec<u8> = slice.get_mapped_range().to_vec();
        read.unmap();
        let mut cur = 32usize;
        let mut seen: HashSet<Key> = HashSet::new();
        for p in &pend {
            for s in 0..p.lay_n {
                let w = u32::from_le_bytes(raw[cur..cur + 4].try_into().unwrap());
                cur += 4;
                if w != 0 {
                    if let Some(k) = v.slot_keys.get(s) {
                        if *k != (i32::MIN, i32::MIN) && v.slots.contains_key(k) && seen.insert(*k) {
                            out_dirty.push(*k);
                        }
                    }
                }
            }
            for _ in 0..p.prev_n {
                out_prev.push(u32::from_le_bytes(raw[cur..cur + 4].try_into().unwrap()) != 0);
                cur += 4;
            }
        }
        if std::env::var_os("PAINT_VRAM_TIME").is_some() {
            eprintln!("xiaop_poll dirty={} {:.2} ms", out_dirty.len(), t_px.elapsed().as_secs_f64() * 1000.0);
        }
        true
    }

    pub fn vram_drop_pending(&self) {
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = guard.as_mut() {
            v.pending.clear();
        }
    }

    pub fn vram_poll_hits(&self, out_lay: &mut Vec<Vec<bool>>, out_prev: &mut Vec<Vec<bool>>) -> bool {
        let t_ph = std::time::Instant::now();
        out_lay.clear();
        out_prev.clear();
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return true };
        let pend = std::mem::take(&mut v.pending);
        if pend.is_empty() {
            return true;
        }
        let mut total: u64 = 32;
        for p in &pend {
            total += (p.lay_n + p.prev_n) as u64 * 4;
        }
        let read = self.ensure_read(&mut v.hits_read, total);
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&v.mix_state, 0, &read, 0, 32);
        let mut off = 32u64;
        for p in &pend {
            let lb = p.lay_n as u64 * 4;
            if lb > 0 {
                enc.copy_buffer_to_buffer(&p.lay, 0, &read, off, lb);
                off += lb;
            }
            if let Some(pb) = &p.prev {
                let pbts = p.prev_n as u64 * 4;
                enc.copy_buffer_to_buffer(pb, 0, &read, off, pbts);
                off += pbts;
            }
        }
        self.queue.submit(Some(enc.finish()));
        let slice = read.slice(..total);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res.is_ok());
        });
        self.device.poll(wgpu::Maintain::Wait);
        if !rx.recv_timeout(Duration::from_millis(3000)).unwrap_or(false) {
            read.unmap();
            return false;
        }
        let raw: Vec<u8> = slice.get_mapped_range().to_vec();
        read.unmap();
        let f = |o: usize| f32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
        if f(16) > 0.5 {
            v.last_paint = Some([f(0) as f64, f(4) as f64, f(8) as f64, f(12) as f64]);
        }
        let mut cur = 32usize;
        for p in &pend {
            let mut lay = Vec::with_capacity(p.lay_n);
            for _ in 0..p.lay_n {
                lay.push(u32::from_le_bytes(raw[cur..cur + 4].try_into().unwrap()) != 0);
                cur += 4;
            }
            out_lay.push(lay);
            let mut prev = Vec::with_capacity(p.prev_n);
            for _ in 0..p.prev_n {
                prev.push(u32::from_le_bytes(raw[cur..cur + 4].try_into().unwrap()) != 0);
                cur += 4;
            }
            out_prev.push(prev);
        }
        if std::env::var_os("PAINT_VRAM_TIME").is_some() { eprintln!("poll_hits {:.2} ms", t_ph.elapsed().as_secs_f64() * 1000.0); }
        true
    }

    pub fn vram_poll_hits_flush(
        &self,
        masks: &[Vec<bool>],
        targets: &mut HashMap<Key, Tile<Px>>,
        out_lay: &mut Vec<Vec<bool>>,
        out_prev: &mut Vec<Vec<bool>>,
    ) -> Option<bool> {
        out_lay.clear();
        out_prev.clear();
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let v = guard.as_mut()?;
        let pend = std::mem::take(&mut v.pending);
        if pend.is_empty() {
            return Some(true);
        }
        // Какие плитки чистой краски выгрузить вместе с отметками попаданий.
        // Ключи, отмеченные `masks`, но не попавшие в кадр/слот, остаются только отметками.
        let mut uniq: Vec<(u32, Key)> = Vec::new();
        let mut seen: HashSet<Key> = HashSet::new();
        for (pi, p) in pend.iter().enumerate() {
            let mask = masks.get(pi);
            for (ki, &k) in p.keys.iter().enumerate() {
                if !mask.and_then(|m| m.get(ki)).copied().unwrap_or(false) {
                    continue;
                }
                if !seen.insert(k) {
                    continue;
                }
                if let Some(slot) = v.slots.get(&k).copied() {
                    uniq.push((slot, k));
                }
            }
        }
        if uniq.len() > 4096 {
            // слишком много плиток на один кадр — пусть решает прежний путь
            v.pending = pend;
            return None;
        }
        uniq.sort_unstable_by_key(|x| x.0);
        let mut key_idx: HashMap<Key, usize> = HashMap::with_capacity(uniq.len());
        for (i, (_, k)) in uniq.iter().enumerate() {
            key_idx.insert(*k, i);
        }
        let flags_total: u64 = pend.iter().map(|p| (p.lay_n + p.prev_n) as u64 * 4).sum();
        let pix_base = 32 + flags_total;
        let total = pix_base + uniq.len() as u64 * Self::VRAM_TILE_BYTES;
        let read = self.ensure_read(&mut v.hits_read, total);
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_buffer(&v.mix_state, 0, read, 0, 32);
        let mut off = 32u64;
        for p in &pend {
            let lb = p.lay_n as u64 * 4;
            if lb > 0 {
                enc.copy_buffer_to_buffer(&p.lay, 0, read, off, lb);
                off += lb;
            }
            if let Some(pb) = &p.prev {
                let pbts = p.prev_n as u64 * 4;
                enc.copy_buffer_to_buffer(pb, 0, read, off, pbts);
                off += pbts;
            }
        }
        // Плитки — подряд по слоту, соседние слоты одним копированием (как в vram_flush).
        let mut i = 0usize;
        while i < uniq.len() {
            let mut len = 1usize;
            while i + len < uniq.len() && uniq[i + len].0 == uniq[i].0 + len as u32 {
                len += 1;
            }
            enc.copy_buffer_to_buffer(
                &v.paint,
                uniq[i].0 as u64 * Self::VRAM_TILE_BYTES,
                read,
                pix_base + i as u64 * Self::VRAM_TILE_BYTES,
                len as u64 * Self::VRAM_TILE_BYTES,
            );
            i += len;
        }
        self.queue.submit(Some(enc.finish()));
        let slice = read.slice(..total);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res.is_ok());
        });
        self.device.poll(wgpu::Maintain::Wait);
        if !rx.recv_timeout(Duration::from_millis(3000)).unwrap_or(false) {
            read.unmap();
            return Some(false);
        }
        let ok = (|| -> bool {
            let mapped = slice.get_mapped_range();
            let raw: &[u8] = &mapped[..total as usize];
            let f = |o: usize| f32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
            if f(16) > 0.5 {
                v.last_paint = Some([f(0) as f64, f(4) as f64, f(8) as f64, f(12) as f64]);
            }
            let mut cur = 32usize;
            for p in &pend {
                let mut lay = Vec::with_capacity(p.lay_n);
                for _ in 0..p.lay_n {
                    lay.push(u32::from_le_bytes(raw[cur..cur + 4].try_into().unwrap()) != 0);
                    cur += 4;
                }
                out_lay.push(lay);
                let mut prev = Vec::with_capacity(p.prev_n);
                for _ in 0..p.prev_n {
                    prev.push(u32::from_le_bytes(raw[cur..cur + 4].try_into().unwrap()) != 0);
                    cur += 4;
                }
                out_prev.push(prev);
            }
            // Скопировать попавшие плитки чистой краски в итоговые.
            let mut need: Vec<(Key, usize)> = Vec::new();
            let mut got_hit: HashSet<Key> = HashSet::new();
            for (pi, p) in pend.iter().enumerate() {
                let lh = &out_lay[pi];
                for (ki, &k) in p.keys.iter().enumerate() {
                    if ki < lh.len() && lh[ki] && got_hit.insert(k) {
                        if let Some(&idx) = key_idx.get(&k) {
                            need.push((k, idx));
                        }
                    }
                }
            }
            if !need.is_empty() {
                for (k, _) in &need {
                    targets.entry(*k).or_insert_with(|| Tile::filled(Px::default()));
                }
                const TILE_BYTES: usize = TILE_LEN * 8;
                let base = raw.as_ptr() as usize + pix_base as usize;
                let dst_addr: Vec<usize> = need
                    .iter()
                    .map(|(k, _)| targets.get_mut(k).map_or(0, |t| t.0.as_mut_ptr() as usize))
                    .collect();
                let n = need.len();
                let copy_one = |j: usize| {
                    if dst_addr[j] == 0 {
                        return;
                    }
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            (base + need[j].1 * TILE_BYTES) as *const u8,
                            dst_addr[j] as *mut u8,
                            TILE_BYTES,
                        );
                    }
                };
                if n >= 128 {
                    let mut todo: Vec<usize> = (0..n).collect();
                    paint_core::par::for_each(&mut todo, |j| copy_one(*j));
                } else {
                    for j in 0..n {
                        copy_one(j);
                    }
                }
            }
            true
        })();
        read.unmap();
        Some(ok)
    }

    pub fn vram_last_paint(&self) -> Option<[f64; 4]> {
        let guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|v| v.last_paint)
    }
    /// Плитка из сырых байтов раскладки шейдера (`u16 r,g,b,a` подряд, little-endian).
    fn tile_from_raw(src: &[u8]) -> Tile<Px> {
        debug_assert_eq!(src.len(), TILE_LEN * 8);
        #[cfg(target_endian = "little")]
        unsafe {
            let mut v: Vec<Px> = Vec::with_capacity(TILE_LEN);
            std::ptr::copy_nonoverlapping(src.as_ptr(), v.as_mut_ptr() as *mut u8, TILE_LEN * 8);
            v.set_len(TILE_LEN);
            Tile(v.into_boxed_slice())
        }
        #[cfg(not(target_endian = "little"))]
        {
            let mut t = Tile::filled([0u16; 4]);
            for (i, c) in src.chunks_exact(8).enumerate() {
                let w = u64::from_le_bytes(c.try_into().unwrap());
                t.0[i] = [w as u16, (w >> 16) as u16, (w >> 32) as u16, (w >> 48) as u16];
            }
            t
        }
    }

    pub fn vram_flush(&self, keys: &[Key], view: &[bool], targets: &mut HashMap<Key, Tile<Px>>) -> bool {
        let t_flush0 = std::time::Instant::now();
        let mut guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_mut() else { return false };
        let mut order: Vec<(u8, u32, Key)> = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            if let Some(s) = v.slots.get(k) {
                order.push((view.get(i).copied().unwrap_or(false) as u8, *s, *k));
            }
        }
        if order.is_empty() {
            return true;
        }
        order.sort_unstable();
        let total = order.len() as u64 * Self::VRAM_TILE_BYTES;
        let read = self.ensure_read(&mut v.flush_read, total);
        let mut enc = self.device.create_command_encoder(&Default::default());
        let mut j = 0usize;
        while j < order.len() {
            let mut len = 1usize;
            while j + len < order.len() && order[j + len].0 == order[j].0 && order[j + len].1 == order[j].1 + len as u32 {
                len += 1;
            }
            let src = if order[j].0 != 0 { &v.view } else { &v.paint };
            enc.copy_buffer_to_buffer(src, order[j].1 as u64 * Self::VRAM_TILE_BYTES, &read, j as u64 * Self::VRAM_TILE_BYTES, len as u64 * Self::VRAM_TILE_BYTES);
            j += len;
        }
        self.queue.submit(Some(enc.finish()));
        let t_sub = std::time::Instant::now();
        let slice = read.slice(..total);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res.is_ok());
        });
        self.device.poll(wgpu::Maintain::Wait);
        if !rx.recv_timeout(Duration::from_millis(3000)).unwrap_or(false) {
            read.unmap();
            return false;
        }
        let t_wait = std::time::Instant::now();
        {
            let mapped = slice.get_mapped_range();
            for (_v, _slot, k) in order.iter() {
                targets.entry(*k).or_insert_with(|| Tile::filled(Px::default()));
            }
            const TILE_BYTES: usize = TILE_LEN * 8;
            let src_addr = mapped.as_ptr() as usize;
            let dst_addr: Vec<usize> = order
                .iter()
                .map(|(_, _, k)| targets.get_mut(k).map_or(0, |t| t.0.as_mut_ptr() as usize))
                .collect();
            let n = order.len();
            let mut todo: Vec<usize> = (0..n).collect();
            if n >= 128 {
                paint_core::par::for_each(&mut todo, |j| {
                    let j = *j;
                    if dst_addr[j] != 0 {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                (src_addr + j * TILE_BYTES) as *const u8,
                                dst_addr[j] as *mut u8,
                                TILE_BYTES,
                            );
                        }
                    }
                });
            } else {
                for j in 0..n {
                    if dst_addr[j] != 0 {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                (src_addr + j * TILE_BYTES) as *const u8,
                                dst_addr[j] as *mut u8,
                                TILE_BYTES,
                            );
                        }
                    }
                }
            }
        }
        read.unmap();
        if std::env::var_os("PAINT_VRAM_TIME").is_some() {
            let t_end = std::time::Instant::now();
            eprintln!(
                "vram_flush tiles={} submit={:.2} wait={:.2} copy={:.2} total={:.2}",
                order.len(),
                t_sub.duration_since(t_flush0).as_secs_f64() * 1000.0,
                t_wait.duration_since(t_sub).as_secs_f64() * 1000.0,
                t_end.duration_since(t_wait).as_secs_f64() * 1000.0,
                t_end.duration_since(t_flush0).as_secs_f64() * 1000.0
            );
        }
        true
    }

    /// Скопировать готовые `view`-плитки видеопамяти прямо в атлас живого показа (без
    /// возврата на процессор). `copies` — (ключ плитки, слот атласа).
    pub fn copy_vram_views_to_atlas(&self, copies: &[(Key, u32)], atlas: &wgpu::Texture, enc: &mut wgpu::CommandEncoder) -> bool {
        if copies.is_empty() {
            return true;
        }
        let guard = self.vram.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = guard.as_ref() else { return false };
        let src_buf = if v.preview_is_paint { &v.paint } else { &v.view };
        for (key, dst) in copies {
            let Some(&src) = v.slots.get(key) else { continue };
            enc.copy_buffer_to_texture(
                wgpu::ImageCopyBuffer {
                    buffer: src_buf,
                    layout: wgpu::ImageDataLayout {
                        offset: src as u64 * Self::VRAM_TILE_BYTES,
                        bytes_per_row: Some(64 * 8),
                        rows_per_image: Some(64),
                    },
                },
                wgpu::ImageCopyTexture {
                    texture: atlas,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: (dst % 64) * 64,
                        y: ((dst / 64) % 64) * 64,
                        z: dst / 4096,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            );
        }
        true
    }
}

pub fn copy_vram_views_to_atlas(copies: &[(Key, u32)], atlas: &wgpu::Texture, enc: &mut wgpu::CommandEncoder) -> bool {
    let Some(g) = current() else { return false };
    g.copy_vram_views_to_atlas(copies, atlas, enc)
}

/// Какие из перечисленных плиток реально лежат в текущем видеопамятном предпросмотре.
/// `None` — глобального видеопамятного контекста нет (например, в юнит-тесте без окна).
/// Копирование «отсутствующих» плиток молча пропускается, поэтому такие ключи нельзя
/// считать предпросмотром: иначе слот атласа окажется пустым (белый квадрат).
pub fn vram_views_present(keys: &std::collections::HashSet<Key>) -> Option<std::collections::HashSet<Key>> {
    let g = current()?;
    let guard = g.vram.lock().unwrap_or_else(|e| e.into_inner());
    let Some(v) = guard.as_ref() else { return Some(std::collections::HashSet::new()) };
    Some(keys.iter().copied().filter(|k| v.slots.contains_key(k)).collect())
}

/// Все ли перечисленные плитки реально лежат в текущем видеопамятном предпросмотре.
pub fn vram_views_ready(keys: &[Key]) -> bool {
    let Some(g) = current() else { return keys.is_empty() };
    let guard = g.vram.lock().unwrap_or_else(|e| e.into_inner());
    let Some(v) = guard.as_ref() else { return keys.is_empty() };
    keys.iter().all(|k| v.slots.contains_key(k))
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Uint,
            view_dimension: wgpu::TextureViewDimension::D2Array,
            multisampled: false,
        },
        count: None,
    }
}

/// Обычная float-текстура 2D (узор).
fn tex2d_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn sampler_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

fn make_pipeline(device: &wgpu::Device, label: &str, src: &str, entry: &str, entries: &[wgpu::BindGroupLayoutEntry]) -> wgpu::ComputePipeline {
    let src = dualize_shader(src.to_string());
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(src.into()),
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[&layout],
        push_constant_ranges: &[],
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: Some(&pl),
        module: &module,
        entry_point: entry,
        compilation_options: Default::default(),
        cache: None,
    })
}

fn u32_bytes(v: &[u32]) -> Vec<u8> {
    #[cfg(target_endian = "little")]
    {
        unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 4).to_vec() }
    }
    #[cfg(not(target_endian = "little"))]
    {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }
}

impl Gpu {
    fn blur_tile_pipeline(&self) -> &wgpu::ComputePipeline {
        self.blur_pipes.tile.get_or_init(|| {
            make_pipeline(&self.device, "gpu_tip_blur_tile", BLUR_TILE_SHADER, "tile_main", &[storage(0, true), storage(1, true), storage(2, false), uniform_entry(3)])
        })
    }
    fn blur_box_pipeline(&self) -> &wgpu::ComputePipeline {
        self.blur_pipes.bx.get_or_init(|| {
            make_pipeline(&self.device, "gpu_tip_blur_box", BLUR_BOX_SHADER, "box_main", &[storage(0, true), storage(1, false), uniform_entry(2)])
        })
    }
    fn blur_apply_pipeline(&self) -> &wgpu::ComputePipeline {
        self.blur_pipes.apply.get_or_init(|| {
            let src = grain_shader(7, BLUR_APPLY_SHADER);
            make_pipeline(
                &self.device,
                "gpu_tip_blur_apply",
                &src,
                "apply_main",
                &[storage(0, true), storage(1, true), storage(2, false), storage(3, true), storage(4, false), tex_entry(5), uniform_entry(6), storage(7, true)],
            )
        })
    }
    fn xiaop_init_pipeline(&self) -> &wgpu::ComputePipeline {
        self.blur_pipes.init.get_or_init(|| {
            make_pipeline(&self.device, "gpu_tip_xiaop_init", XIAOP_INIT_SHADER, "init_main", &[storage(0, true), storage(1, true), storage(2, false), uniform_entry(3)])
        })
    }
    fn xiaop_dab_pipeline(&self) -> &wgpu::ComputePipeline {
        self.blur_pipes.dab.get_or_init(|| {
            let src = grain_shader(7, XIAOP_DAB_SHADER);
            make_pipeline(
                &self.device,
                "gpu_tip_xiaop_dab",
                &src,
                "dab_main",
                &[storage(0, true), storage(1, true), storage(2, false), storage(3, false), storage(4, false), tex_entry(5), uniform_entry(6), storage(7, true), tex2d_entry(8), sampler_entry(9)],
            )
        })
    }
    /// Буферы сетки размытия не меньше `cells` клеток (переиспользуются между шагами).
    fn blur_scratch(&self, v: &mut Vram, cells: u32) -> bool {
        if let Some((_, _, cap)) = &v.blur_scratch {
            if *cap >= cells {
                return true;
            }
        }
        let bytes = cells as u64 * 16;
        if !self.limits_ok(&[bytes]) {
            return false;
        }
        let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        let a = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("gpu_tip_blur_a"), size: bytes, usage, mapped_at_creation: false });
        let b = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("gpu_tip_blur_b"), size: bytes, usage, mapped_at_creation: false });
        v.blur_scratch = Some((a, b, cells));
        true
    }
    fn xiaop_carry_buf(&self, v: &mut Vram, cells: u32) -> bool {
        if let Some((_, cap)) = &v.xiaop_carry {
            if *cap >= cells {
                return true;
            }
        }
        let bytes = cells as u64 * 16;
        if !self.limits_ok(&[bytes]) {
            return false;
        }
        let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
        let carry = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("gpu_tip_xiaop_carry"), size: bytes, usage, mapped_at_creation: false });
        v.xiaop_carry = Some((carry, cells));
        true
    }
    /// Добавить в кодировщик размытие пачки: пересчёт загруженных плиток в сетке, четыре
    /// прохода скользящего среднего и возврат в paint-сляб. `dab_buf`/`job_buf` — общая
    /// раскладка `Dab`/`Job` пачки; `hit_mode = 0` — отметки по номеру задания, `1` — по слоту.
    #[allow(clippy::too_many_arguments)]
    fn encode_blur(
        &self,
        enc: &mut wgpu::CommandEncoder,
        v: &mut Vram,
        blur: &paint_core::tip_gpu::VramBlur,
        dab_buf: &wgpu::Buffer,
        job_buf: &wgpu::Buffer,
        tv: &wgpu::TextureView,
        hits: &wgpu::Buffer,
        grain_buf: &wgpu::Buffer,
        hit_mode: u32,
        n_jobs: u32,
    ) -> bool {
        use wgpu::util::DeviceExt;
        let cells = blur.w as u64 * blur.h as u64;
        if cells == 0 || cells > 64_000_000 || blur.grid.len() as u64 != cells * 4 {
            return false;
        }
        if !self.blur_scratch(v, cells as u32) {
            return false;
        }
        let (a, b) = {
            let (a, b, _) = v.blur_scratch.as_ref().unwrap();
            (a, b)
        };
        let grid_bytes = u32_bytes(&blur.grid);
        self.queue.write_buffer(a, 0, &grid_bytes);
        let k = 1u32 << blur.level;
        let side = 64u32 >> blur.level;
        // 1) клетки плиток из paint-сляба
        if !blur.tiles.is_empty() {
            let mut job_data = Vec::with_capacity(blur.tiles.len() * 16);
            for kkey in blur.tiles.iter() {
                let Some(slot) = v.slots.get(kkey).copied() else { return false };
                let cx = (kkey.0 * side as i32) - blur.lx0;
                let cy = (kkey.1 * side as i32) - blur.ly0;
                for x in [slot, cx as u32, cy as u32, 0u32] {
                    job_data.extend_from_slice(&x.to_le_bytes());
                }
            }
            let job_buf_b = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_blur_tjobs"), contents: &job_data, usage: wgpu::BufferUsages::STORAGE });
            let mut par = Vec::with_capacity(16);
            for x in [blur.w as i32, blur.h as i32, k as i32, side as i32] {
                par.extend_from_slice(&x.to_le_bytes());
            }
            let par_b = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_blur_tpar"), contents: &par, usage: wgpu::BufferUsages::UNIFORM });
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_blur_tile"),
                layout: &self.blur_tile_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: job_buf_b.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: v.paint.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: a.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: par_b.as_entire_binding() },
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(self.blur_tile_pipeline());
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups(blur.tiles.len() as u32, (side / 8).max(1), (side / 8).max(1));
            }
        }
        // 2) четыре прохода: r1 по строкам/столбцам, затем r2
        let box_pass = |enc: &mut wgpu::CommandEncoder, src: &wgpu::Buffer, dst: &wgpu::Buffer, r: u32, dir: u32| {
            let mut par = Vec::with_capacity(16);
            for x in [blur.w, blur.h, r, dir] {
                par.extend_from_slice(&x.to_le_bytes());
            }
            let par_b = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_blur_bpar"), contents: &par, usage: wgpu::BufferUsages::UNIFORM });
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_blur_box"),
                layout: &self.blur_box_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: src.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: dst.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: par_b.as_entire_binding() },
                ],
            });
            let lines = if dir == 0 { blur.h } else { blur.w };
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(self.blur_box_pipeline());
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(lines.div_ceil(64), 1, 1);
        };
        box_pass(enc, a, b, blur.r1, 0);
        box_pass(enc, b, a, blur.r1, 1);
        box_pass(enc, a, b, blur.r2, 0);
        box_pass(enc, b, a, blur.r2, 1);
        // 3) возврат размытого в чистую краску
        if n_jobs > 0 {
            let mut par = Vec::with_capacity(48);
            for f in [blur.lx0 as f32, blur.ly0 as f32, blur.w as f32, blur.h as f32] {
                par.extend_from_slice(&f.to_le_bytes());
            }
            for f in [k as f32, 0.0f32, 0.0f32, 0.0f32] {
                par.extend_from_slice(&f.to_le_bytes());
            }
            for x in [hit_mode, 0u32, 0u32, 0u32] {
                par.extend_from_slice(&x.to_le_bytes());
            }
            let par_b = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("gpu_tip_blur_apar"), contents: &par, usage: wgpu::BufferUsages::UNIFORM });
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_tip_blur_apply"),
                layout: &self.blur_apply_pipeline().get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: dab_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: job_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: v.paint.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: a.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: hits.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(tv) },
                    wgpu::BindGroupEntry { binding: 6, resource: par_b.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: grain_buf.as_entire_binding() },
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(self.blur_apply_pipeline());
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(n_jobs, 8, 8);
        }
        true
    }
}

fn storage(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

impl TipGpu for Gpu {
    fn mask(&self, dabs: &[TipDab], hard: &[HardDab], jobs: &mut [MaskJob]) -> bool {
        self.draws.fetch_add(1, Ordering::Relaxed);
        self.mask_tiles(dabs, hard, jobs)
    }

    fn lay(&self, dabs: &[TipDab], jobs: &mut [LayJob], paint: [f64; 4], preserve: bool, sel: &Selection) -> bool {
        self.draws.fetch_add(1, Ordering::Relaxed);
        self.lay_tiles(dabs, jobs, paint, preserve, sel)
    }

    fn set_pattern(&self, pat: Option<&paint_core::pattern::ColorPattern>, origin: [f32; 2], diameter: f32) {
        let mut g = self.pattern.lock().unwrap_or_else(|e| e.into_inner());
        let Some(p) = pat.filter(|p| p.is_valid()) else {
            g.on = 0;
            return;
        };
        // Быстрый отпечаток: указатель буфера, размеры и 16 пробных пикселей — новый образец
        // после взятия пипеткой отличается, и текстура заливается заново.
        let ptr = std::sync::Arc::as_ptr(&p.pixels) as *const [f32; 4] as usize;
        let n = p.pixels.len();
        let mut sum = 1469598103934665603u64;
        for i in 0..n.min(16) {
            let q = &p.pixels[(i * n.saturating_sub(1) / 15.max(1)).min(n - 1)];
            for v in q {
                sum ^= u64::from(v.to_bits());
                sum = sum.wrapping_mul(1099511628211);
            }
        }
        let key = (ptr, p.width, p.height, sum);
        if g.key != Some(key) {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gpu_tip_pattern"),
                size: wgpu::Extent3d { width: p.width, height: p.height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let mut bytes = Vec::with_capacity((p.width * p.height * 4) as usize);
            for c in p.pixels.iter() {
                bytes.push((c[0].clamp(0.0, 1.0) * 255.0).round() as u8);
                bytes.push((c[1].clamp(0.0, 1.0) * 255.0).round() as u8);
                bytes.push((c[2].clamp(0.0, 1.0) * 255.0).round() as u8);
                bytes.push((c[3].clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            self.queue.write_texture(
                wgpu::ImageCopyTexture { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &bytes,
                wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(p.width * 4), rows_per_image: Some(p.height) },
                wgpu::Extent3d { width: p.width, height: p.height, depth_or_array_layers: 1 },
            );
            g.view = Some(tex.create_view(&wgpu::TextureViewDescriptor::default()));
            g.tex = Some(tex);
            g.key = Some(key);
            g.hold = Some(p.pixels.clone());
        }
        let maxdim = p.width.max(p.height).max(1) as f32;
        let dia = diameter.max(1.0);
        g.po = [
            origin[0],
            origin[1],
            (dia * p.width as f32 / maxdim).max(1e-3),
            (dia * p.height as f32 / maxdim).max(1e-3),
        ];
        g.on = 1;
    }

    fn vram_begin(&self, cap: u32) -> bool {
        self.draws.fetch_add(1, Ordering::Relaxed);
        Gpu::vram_begin(self, cap)
    }

    fn vram_put(&self, keys: &[Key], paint: &[Option<&Tile<Px>>], base: &[Option<&Tile<Px>>]) -> bool {
        Gpu::vram_put(self, keys, paint, base)
    }

    fn vram_put_cov(&self, keys: &[Key], cov: &[&Tile<u16>]) -> bool {
        Gpu::vram_put_cov(self, keys, cov)
    }

    fn vram_cov_add(&self, dabs: &[TipDab], jobs: &[paint_core::tip_gpu::VramCovJob], mode: u32) -> bool {
        Gpu::vram_cov_add(self, dabs, jobs, mode)
    }

    fn vram_cov_add_full(&self, dabs: &[TipDab], jobs: &[paint_core::tip_gpu::VramCovJob], hard: &[paint_core::tip_gpu::HardDab], mode: u32) -> bool {
        Gpu::vram_cov_add_full(self, dabs, jobs, hard, mode)
    }

    fn vram_cov_neighbours(&self, keys: &[Key]) -> Vec<Key> {
        Gpu::vram_cov_neighbours(self, keys)
    }

    fn vram_cov_keys(&self) -> Vec<Key> {
        Gpu::vram_cov_keys(self)
    }

    fn vram_sample(&self, dabs: &[TipDab], jobs: &[VramJob], view: &[bool], sums: &mut Vec<[u32; 4]>, counts: &mut Vec<u32>) -> bool {
        Gpu::vram_sample(self, dabs, jobs, view, sums, counts)
    }

    fn vram_lay(&self, dabs: &[TipDab], jobs: &mut [VramJob], paint: [f64; 4], preserve: bool) -> bool {
        self.vram_lay_impl(dabs, jobs, paint, preserve, false, true)
    }

    fn vram_pattern_lay(&self, dabs: &[TipDab], jobs: &mut [VramJob], preserve: bool) -> bool {
        self.vram_lay_impl(dabs, jobs, [1.0; 4], preserve, true, false)
    }

    fn vram_preview(&self, jobs: &mut [VramJob], wet: VramWet) -> bool {
        Gpu::vram_preview(self, jobs, wet)
    }

    fn vram_flush(&self, keys: &[Key], view: &[bool], target: &mut HashMap<Key, Tile<Px>>) -> bool {
        Gpu::vram_flush(self, keys, view, target)
    }

    fn vram_wet_plain(&self, keys: &[Key], preserve: bool, rgb: [u8; 3], wet: paint_core::tip_gpu::VramWet, erase: bool, effect: Option<paint_core::blend::BlendMode>) -> bool {
        Gpu::vram_wet_plain(self, keys, preserve, rgb, wet, erase, effect)
    }

    fn vram_step(&self, dabs: &[TipDab], sample_jobs: &[VramJob], jobs: &[VramJob], pkeys: &[Key], sample_view: &[bool], mix: paint_core::tip_gpu::VramMix, wet: Option<paint_core::tip_gpu::VramWet>, preserve: bool, blur: Option<&paint_core::tip_gpu::VramBlur>, do_lay: bool) -> bool {
        Gpu::vram_step(self, dabs, sample_jobs, jobs, pkeys, sample_view, mix, wet, preserve, blur, do_lay)
    }

    fn vram_step_fused(&self, dabs: &[TipDab], tiles: &[[u32; 4]], keys: &[Key], batches: &[[u32; 4]], stages: &[[f32; 4]], brush: [f32; 4], preserve: bool) -> bool {
        Gpu::vram_step_fused(self, dabs, tiles, keys, batches, stages, brush, preserve)
    }

    fn vram_slots(&self, keys: &[Key]) -> Option<Vec<u32>> {
        Gpu::vram_slots(self, keys)
    }

    fn vram_xiaop_step(&self, dabs: &[TipDab], par: &[paint_core::tip_gpu::VramXiaopDab], init: Option<paint_core::tip_gpu::VramXiaopInit>, blur: Option<&paint_core::tip_gpu::VramBlur>, jobs: &[VramJob], pkeys: &[Key], wet: Option<paint_core::tip_gpu::VramWet>, preserve: bool) -> bool {
        Gpu::vram_xiaop_step(self, dabs, par, init, blur, jobs, pkeys, wet, preserve)
    }

    fn vram_poll_xiaop(&self, dirty: &mut Vec<Key>, prev: &mut Vec<bool>) -> bool {
        Gpu::vram_poll_xiaop(self, dirty, prev)
    }

    fn vram_poll_hits(&self, lay: &mut Vec<Vec<bool>>, prev: &mut Vec<Vec<bool>>) -> bool {
        Gpu::vram_poll_hits(self, lay, prev)
    }

    fn vram_drop_pending(&self) {
        Gpu::vram_drop_pending(self)
    }

    fn vram_poll_hits_flush(&self, masks: &[Vec<bool>], target: &mut HashMap<Key, Tile<Px>>, lay: &mut Vec<Vec<bool>>, prev: &mut Vec<Vec<bool>>) -> Option<bool> {
        Gpu::vram_poll_hits_flush(self, masks, target, lay, prev)
    }

    fn vram_last_paint(&self) -> Option<[f64; 4]> {
        Gpu::vram_last_paint(self)
    }

    fn vram_end(&self) {
        Gpu::vram_end(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paint_core::stroke::{Grain, Tip};
    use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};

    fn device() -> Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>)> {
        let backends = wgpu::util::backend_bits_from_env().unwrap_or(wgpu::Backends::PRIMARY);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends, ..Default::default() });
        let adapter = instance.enumerate_adapters(backends).into_iter().next()?;
        let desc = wgpu::DeviceDescriptor { label: Some("gpu_tip_test"), required_limits: adapter.limits(), ..Default::default() };
        let (d, q) = pollster::block_on(adapter.request_device(&desc, None)).ok()?;
        Some((Arc::new(d), Arc::new(q)))
    }

    fn star(n: usize) -> Arc<Stamp> {
        let mut alpha = vec![0u8; n * n];
        let c = (n as f32 - 1.0) * 0.5;
        for y in 0..n {
            for x in 0..n {
                let (dx, dy) = (x as f32 - c, y as f32 - c);
                let r = (dx * dx + dy * dy).sqrt() / c;
                let a = (1.0 - r).clamp(0.0, 1.0);
                let spoke = (dx.atan2(dy) * 5.0).cos().abs().powf(0.35);
                alpha[y * n + x] = (a * spoke * 255.0 + 0.5) as u8;
            }
        }
        Arc::new(Stamp::new(n, n, alpha, None))
    }

    fn grain(stamp: Arc<Stamp>) -> Grain {
        Grain {
            blot: None,
            texture: None,
            paper: false,
            by_min_density: false,
            noise: None,
            blot_flip: false,
            blot_flip_alpha: true,
            blot_sharpen: false,
            tex_flip: false,
            bristle: None,
            tip: Some(Tip::new(stamp)),
            proc: None,
        }
    }

    fn grain_proc() -> paint_core::grain::ProcGrain {
        use paint_core::grain::GrainControl;
        paint_core::grain::ProcGrain {
            on: true,
            density: 85.0,
            size: 140.0,
            size_jitter: 55.0,
            density_jitter: 70.0,
            brightness_jitter: 60.0,
            flow_jitter: 45.0,
            control: GrainControl::Pressure,
            brightness_control: GrainControl::Direction,
            flow_control: GrainControl::Off,
        }
    }

    fn draw_grain(mix: bool) -> Vec<[u16; 4]> {
        let mut doc = Document::new(320, 240);
        let bp = params(mix);
        let mut stroke = Stroke::new(bp);
        let mut g = grain(star(96));
        g.proc = Some(grain_proc());
        stroke.set_grain(Some(g));
        let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
        for i in 0..28 {
            let t = i as f32 / 27.0;
            let p = InputPoint {
                x: 30.0 + t * 260.0,
                y: 120.0 + (t * 7.0).sin() * 60.0,
                pressure: 0.35 + 0.65 * t,
            };
            live.stroke.add_point(p);
            doc.live_update(&mut live);
        }
        doc.live_finish(live);
        let mut out = Vec::with_capacity((doc.width * doc.height) as usize);
        for y in 0..doc.height as i32 {
            for x in 0..doc.width as i32 {
                out.push(doc.layers[0].pixels.get(x, y));
            }
        }
        out
    }

    fn params(mix: bool) -> BrushParams {
        let mut p = BrushParams::default();
        p.size = 110.0;
        p.hardness = 1.0;
        p.spacing = 0.1;
        p.density = 1.0;
        p.density_by_pressure = false;
        p.size_by_pressure = false;
        if mix {
            p.mix = Some(paint_core::mix::MixParams::new(0.0, 0.0, 0.5));
        }
        p
    }

    fn draw(mix: bool) -> Vec<[u16; 4]> {
        draw_with_hardness(mix, 1.0)
    }

    fn draw_with_hardness(mix: bool, hardness: f32) -> Vec<[u16; 4]> {
        let mut doc = Document::new(320, 240);
        let mut bp = params(mix);
        bp.hardness = hardness;
        let mut stroke = Stroke::new(bp);
        stroke.set_grain(Some(grain(star(96))));
        let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
        for i in 0..28 {
            let t = i as f32 / 27.0;
            let p = InputPoint {
                x: 30.0 + t * 260.0,
                y: 120.0 + (t * 7.0).sin() * 60.0,
                pressure: 1.0,
            };
            live.stroke.add_point(p);
            doc.live_update(&mut live);
        }
        doc.live_finish(live);
        let mut out = Vec::with_capacity((doc.width * doc.height) as usize);
        for y in 0..doc.height as i32 {
            for x in 0..doc.width as i32 {
                out.push(doc.layers[0].pixels.get(x, y));
            }
        }
        out
    }

    /// Видеокарта и процессор дают одинаковый мазок отпечатком-картинкой — и в смешивающем
    /// пути, где каждый отпечаток несёт свою непрозрачность, решённую по шагу и диаметру.
    /// Разница — только в младших битах округления.
    #[test]
    fn tip_matches_cpu() {
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        for mix in [false, true] {
            let got = draw(mix);
            paint_core::tip_gpu::set(None);
            let want = draw(mix);
            paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
            assert!(gpu.draws.load(Ordering::Relaxed) > 0, "GPU-путь не включился (mix={mix})");
            let mut worst = 0i32;
            for (a, b) in got.iter().zip(&want) {
                for c in 0..4 {
                    worst = worst.max((a[c] as i32 - b[c] as i32).abs());
                }
            }
            eprintln!("gpu_tip mix={mix}: худшая разница {worst}");
            assert!(worst <= 3, "mix={mix}: разница {worst}");
        }
        paint_core::tip_gpu::set(None);
    }

    fn draw_pattern(kind: u8) -> Vec<[u16; 4]> {
        let steps = 32usize;
        let kind = kind % 100;
        let mut doc = Document::new(320, 240);
        let mut bp = BrushParams::default();
        bp.size = 70.0;
        bp.hardness = 1.0;
        bp.spacing = 0.15;
        bp.density = 1.0;
        bp.density_by_pressure = false;
        bp.size_by_pressure = false;
        match kind {
            1 => {
                bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 2.0, strength: 1.0, softness: 0.0, darken: 0.3, saturation: 0.3, solid: false });
            }
            2 => bp.mix = Some(paint_core::mix::MixParams::new(0.4, 0.2, 0.5)),
            3 => {
                let mut m = paint_core::mix::MixParams::new(0.4, 0.2, 0.5);
                m.mode = paint_core::mix::MixMode::Xiaop;
                bp.mix = Some(m);
            }
            4 => {
                bp.mix = Some(paint_core::mix::MixParams::new(0.4, 0.2, 0.5));
                bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 1.0, strength: 1.0, softness: 0.0, darken: 0.15, saturation: 0.15, solid: false });
            }
            5 => {
                let mut m = paint_core::mix::MixParams::new(0.4, 0.2, 0.5);
                m.mode = paint_core::mix::MixMode::Xiaop;
                bp.mix = Some(m);
                bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 1.0, strength: 1.0, softness: 0.0, darken: 0.15, saturation: 0.15, solid: false });
            }
            6 => {
                bp.size = 120.0;
                bp.spacing = 0.12;
                let mut m = paint_core::mix::MixParams::new(0.4, 0.2, 0.5);
                m.mode = paint_core::mix::MixMode::Xiaop;
                bp.mix = Some(m);
                bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 1.0, strength: 1.0, softness: 0.0, darken: 0.15, saturation: 0.15, solid: false });
            }
            _ => {}
        }
        let mut stroke = Stroke::new(bp);
        if kind == 6 {
            stroke.set_grain(Some(grain(star(96))));
        }
        let mut rgba = vec![[0u8, 0, 0, 255]; 50 * 50];
        for y in 0..50 {
            for x in 0..50 {
                rgba[y * 50 + x] = if (x / 10 + y / 10) % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            }
        }
        stroke.set_pattern(Some(paint_core::pattern::ColorPattern::from_rgba8(50, 50, &rgba)));
        let mut live = LiveStroke::new(vec![0], stroke, [0, 255, 0]);
        live.stroke.set_bounds(320, 240);
        for i in 0..steps {
            let t = i as f32 / (steps - 1) as f32;
            live.stroke.add_point(InputPoint { x: 40.0 + t * 240.0, y: 120.0, pressure: 1.0 });
            doc.live_update(&mut live);
        }
        doc.live_finish(live);
        let mut out = Vec::with_capacity((doc.width * doc.height) as usize);
        for y in 0..doc.height as i32 {
            for x in 0..doc.width as i32 {
                out.push(doc.layers[0].pixels.get(x, y));
            }
        }
        out
    }

    /// Узор с холста на видеокарте: обычный мазок, влажный край, SAI-смешивание и «小p»
    /// действительно рисуют цветами образца, а не сплошным цветом кисти.
    #[test]
    fn pattern_gpu_paths_draw_pattern_colours() {
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        paint_core::tip_gpu::set_live_preview(true);
        for kind in 0..7u8 {
            let before = gpu.draws.load(Ordering::Relaxed);
            let px = draw_pattern(kind);
            let mut red = 0;
            let mut blue = 0;
            let mut green = 0;
            for p in &px {
                if p[3] < 8000 {
                    continue;
                }
                if p[0] > p[2] + 4000 && p[0] > p[1] + 4000 {
                    red += 1;
                } else if p[2] > p[0] + 4000 && p[2] > p[1] + 4000 {
                    blue += 1;
                } else if p[1] > p[0] + 4000 && p[1] > p[2] + 4000 {
                    green += 1;
                }
            }
            eprintln!("pattern kind={kind}: red={red} blue={blue} green={green} draws={}", gpu.draws.load(Ordering::Relaxed) - before);
            assert!(gpu.draws.load(Ordering::Relaxed) > before, "kind={kind}: GPU-путь узора не включился");
            assert!(red > 100 && blue > 100, "kind={kind}: узор не нарисован red={red} blue={blue}");
            assert!(green * 5 < red + blue, "kind={kind}: слишком много сплошного цвета кисти green={green}");
        }
        paint_core::tip_gpu::set_live_preview(false);
        paint_core::tip_gpu::set(None);
    }

    /// Узор на видеокарте центрирован на КАЖДОМ отпечатке: в середине любого отпечатка
    /// мазка цвет совпадает с центром образца, а не «плывёт» общей обойной плиткой.
    #[test]
    fn pattern_gpu_dabs_centered_on_pattern() {
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        paint_core::tip_gpu::set(Some(Arc::new(gpu)));
        paint_core::tip_gpu::set_live_preview(true);
        let px = draw_pattern(0);
        // Отпечатки идут с шагом 10.5 px от x=50.5 при y=120; центр образца (блок 2×2
        // шахматки 5×5) — красный. Проверяем несколько отпечатков по всей длине мазка.
        let mut checked = 0;
        for k in 0..16 {
            let x = (50.5 + 10.5 * k as f32).round() as usize;
            let p = px[120 * 320 + x];
            assert!(p[3] > 20000, "dab {k} at x={x} has no paint: {p:?}");
            assert!(p[0] > p[2] + 6000 && p[0] > p[1] + 6000, "dab {k} at x={x} is not centered on pattern red: {p:?}");
            checked += 1;
        }
        assert_eq!(checked, 16);
        // Вне мазка (выше кисти) узора нет — старая общая плитка залила бы весь холст.
        assert_eq!(px[20 * 320 + 160], [0, 0, 0, 0]);
        paint_core::tip_gpu::set_live_preview(false);
        paint_core::tip_gpu::set(None);
    }

    /// Зерно C3: выпеченное на видеокарте поле (compute) и его применение в шейдерах дают
    /// тот же штрих, что и CPU-путь, и в обычном, и в смешивающем режиме.
    #[test]
    fn grain_matches_cpu() {
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        for mix in [false, true] {
            let want = {
                paint_core::tip_gpu::set(None);
                draw_grain(mix)
            };
            let before = gpu.draws.load(Ordering::Relaxed);
            paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
            let got = draw_grain(mix);
            assert!(gpu.draws.load(Ordering::Relaxed) > before, "GPU-путь с зерном не включился (mix={mix})");
            let mut worst = 0i32;
            for (a, b) in got.iter().zip(&want) {
                for c in 0..4 {
                    worst = worst.max((a[c] as i32 - b[c] as i32).abs());
                }
            }
            eprintln!("gpu_tip grain mix={mix}: худшая разница {worst}");
            assert!(worst <= 3, "grain mix={mix}: разница {worst}");
            if !mix {
                // Зерно действительно изменило мазок: иначе сравнение ничего не проверяет.
                paint_core::tip_gpu::set(None);
                let plain = draw(false);
                let changed = want.iter().zip(&plain).filter(|(a, b)| a != b).count();
                assert!(changed > 200, "зерно не изменило результат: {changed} пикселей");
            }
        }
        paint_core::tip_gpu::set(None);
    }

    /// Поля «пятна»/«шума»/текстуры и «锐化» на видеокарте дают тот же штрих, что CPU:
    /// и у отпечатка-картинки, и у круглой кисти, при разных флагах порогов.
    #[test]
    fn grain_fields_match_cpu() {
        use paint_core::paper::PaperTexture;
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        let tex = |seed: u32| -> Arc<PaperTexture> {
            let n = 128usize;
            let gray = (0..n * n)
                .map(|i| {
                    let x = (i % n) as u32;
                    let y = (i / n) as u32;
                    (((x * 37 + y * 53 + ((x * y + seed) % 29) * 7 + seed * 11) % 200) + 28) as u8
                })
                .collect();
            Arc::new(PaperTexture { width: n, height: n, gray, rgb: None })
        };
        let t1 = tex(3);
        let t2 = tex(17);
        let draw_fields = |stamp_case: bool, hardness: f32, flip_alpha: bool, sharpen_only: bool, with_proc: bool| -> Vec<[u16; 4]> {
            let mut doc = Document::new(320, 240);
            let mut bp = params(false);
            bp.hardness = hardness;
            let mut stroke = Stroke::new(bp);
            let mut g = grain(star(96));
            if !stamp_case {
                g.tip = None;
            }
            g.blot_flip_alpha = flip_alpha;
            if sharpen_only {
                g.blot = None;
                g.noise = None;
                g.texture = None;
                g.blot_sharpen = true;
            } else {
                g.blot = Some((Arc::clone(&t1), 0.82, 150));
                g.noise = Some((Arc::clone(&t2), 0.63, 120));
                g.texture = Some((Arc::clone(&t2), 0.57, 140, 23.0));
                g.blot_flip = !flip_alpha;
                g.blot_sharpen = true;
                g.tex_flip = true;
            }
            if with_proc {
                g.proc = Some(grain_proc());
            }
            stroke.set_grain(Some(g));
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            for i in 0..26 {
                let t = i as f32 / 25.0;
                let p = InputPoint {
                    x: 30.0 + t * 260.0,
                    y: 120.0 + (t * 7.0).sin() * 60.0,
                    pressure: 0.45 + 0.55 * t,
                };
                live.stroke.add_point(p);
                doc.live_update(&mut live);
            }
            doc.live_finish(live);
            let mut out = Vec::with_capacity((doc.width * doc.height) as usize);
            for y in 0..doc.height as i32 {
                for x in 0..doc.width as i32 {
                    out.push(doc.layers[0].pixels.get(x, y));
                }
            }
            out
        };
        for (stamp_case, hardness, flip_alpha, sharpen_only, with_proc) in [
            (true, 0.38, true, false, false),
            (true, 0.38, false, false, false),
            (false, 0.38, true, false, false),
            (false, 1.0, true, false, false),
            (false, 1.0, false, false, true),
            (true, 1.0, true, false, true),
            (true, 1.0, true, true, false),
            (false, 1.0, true, true, false),
        ] {
            paint_core::tip_gpu::set(None);
            let want = draw_fields(stamp_case, hardness, flip_alpha, sharpen_only, with_proc);
            let before = gpu.draws.load(Ordering::Relaxed);
            paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
            let got = draw_fields(stamp_case, hardness, flip_alpha, sharpen_only, with_proc);
            assert!(
                gpu.draws.load(Ordering::Relaxed) > before,
                "GPU-путь с полями не включился (stamp={stamp_case}, h={hardness}, flip_alpha={flip_alpha}, sharpen={sharpen_only}, proc={with_proc})"
            );
            let mut worst = 0i32;
            for (a, b) in got.iter().zip(&want) {
                for c in 0..4 {
                    worst = worst.max((a[c] as i32 - b[c] as i32).abs());
                }
            }
            eprintln!(
                "gpu_tip fields stamp={stamp_case} h={hardness} flip_alpha={flip_alpha} sharpen={sharpen_only} proc={with_proc}: худшая разница {worst}"
            );
            // С C3-зерном порог/«锐化» усиливают его 1–2 LSB округления (~19 из 32768);
            // без C3 поля должны совпадать с CPU в пределах 3 единиц покрытия.
            let tol = if with_proc { 24 } else if sharpen_only { 4 } else { 3 };
            assert!(
                worst <= tol,
                "fields stamp={stamp_case} h={hardness} flip_alpha={flip_alpha} sharpen={sharpen_only} proc={with_proc}: разница {worst}"
            );
        }
        paint_core::tip_gpu::set(None);
    }

    /// Жёсткость картинки-отпечатка доходит и до видеокарты: смягчённая картинка лежит в
    /// общем `TipDab`, поэтому GPU и CPU дают одинаковый штрих и в обычном, и в смешивающем
    /// пути, а результат заметно отличается от 100 %.
    #[test]
    fn tip_hardness_matches_cpu() {
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        for mix in [false, true] {
            let hard = draw_with_hardness(mix, 1.0);
            for hardness in [0.0, 0.5, 0.9] {
                paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
                let got = draw_with_hardness(mix, hardness);
                paint_core::tip_gpu::set(None);
                let want = draw_with_hardness(mix, hardness);
                assert!(gpu.draws.load(Ordering::Relaxed) > 0, "GPU-путь не включился (mix={mix}, h={hardness})");
                assert!(got != hard, "жёсткость {hardness} не изменила штрих (mix={mix})");
                let mut worst = 0i32;
                for (a, b) in got.iter().zip(&want) {
                    for c in 0..4 {
                        worst = worst.max((a[c] as i32 - b[c] as i32).abs());
                    }
                }
                assert!(worst <= 3, "mix={mix}, h={hardness}: разница {worst}");
            }
            paint_core::tip_gpu::set(None);
        }
    }

    /// Плитки в видеопамяти (сляб) дают тот же результат, что и обычный путь `lay`, бит в бит,
    /// и умеют копить несколько проходов до одной выгрузки.
    #[test]
    fn resident_tiles_match() {
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        let keys: Vec<Key> = (0..3).flat_map(|y| (0..3).map(move |x| (x, y))).collect();
        let start: Vec<Tile<Px>> = keys
            .iter()
            .enumerate()
            .map(|(n, _)| {
                let mut t = Tile::filled([0u16; 4]);
                for p in t.0.iter_mut() {
                    *p = [1000 + n as u16 * 100, 2000, 3000, 32768];
                }
                t
            })
            .collect();
        let dabs = vec![TipDab {
            stamp: star(96),
            analytic: None,
            x: 96.0,
            y: 96.0,
            r: 110.0,
            cos: 0.94,
            sin: 0.34,
            ratio: 1.0,
            opacity: 0.6,
            cap: 32768,
            clip_r: 110.0 * std::f32::consts::SQRT_2 + 1.0,
            x0: 0,
            y0: 0,
            x1: 191,
            y1: 191,
            grain: None,
            gpu_grain: None,
            paint: None,
            dual: None,
        }];
        let job_list: Vec<(Key, Vec<usize>)> = keys.iter().map(|k| (*k, vec![0usize])).collect();
        let sel = Selection::default();
        let paint = [0.3f64, 0.5, 0.7, 0.8];
        // эталон: два прохода обычным путём
        let mut first: Vec<LayJob> = keys
            .iter()
            .zip(start.iter())
            .map(|(k, t)| LayJob { key: *k, pixels: Some(t.clone()), cov: None, dabs: vec![0], hit: false })
            .collect();
        assert!(gpu.lay(&dabs, &mut first, paint, false, &sel));
        let mut second: Vec<LayJob> = keys
            .iter()
            .zip(first.iter())
            .map(|(k, j)| LayJob { key: *k, pixels: j.pixels.clone(), cov: None, dabs: vec![0], hit: false })
            .collect();
        assert!(gpu.lay(&dabs, &mut second, paint, false, &sel));
        // сляб: заливка один раз, два прохода, одна выгрузка
        assert!(gpu.resident_begin(16));
        let pairs: Vec<(Key, &Tile<Px>)> = keys.iter().zip(start.iter()).map(|(k, t)| (*k, t)).collect();
        assert!(gpu.resident_upload(&pairs));
        assert!(gpu.resident_lay(&dabs, &job_list, paint, false, &sel));
        assert!(gpu.resident_lay(&dabs, &job_list, paint, false, &sel));
        let mut got: HashMap<Key, Tile<Px>> = HashMap::new();
        assert!(gpu.resident_flush_into(&keys, &mut got));
        assert!(gpu.resident_dirty().is_empty());
        for (j, k) in keys.iter().enumerate() {
            let want = second[j].pixels.as_ref().expect("эталон без пикселей");
            let got_t = got.get(k).expect("плитка не выгружена");
            for i in 0..TILE_LEN {
                for c in 0..4 {
                    assert_eq!(got_t.0[i][c], want.0[i][c], "плитка {k:?}, пиксель {i}, канал {c}");
                }
            }
        }
        let _ = gpu.resident_end();
    }

    /// Скорость: тот же мазок 400 px с отпечатком-картинкой на CPU и на видеокарте.
    #[test]
    #[ignore = "замер"]
    fn tip_speed() {
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        let time = |gpu_on: bool, mix: bool| -> f64 {
            paint_core::tip_gpu::set(if gpu_on { Some(Arc::new(gpu.clone())) } else { None });
            let mut doc = Document::new(2400, 1200);
            let mut p = params(mix);
            p.size = 400.0;
            let mut stroke = Stroke::new(p);
            stroke.set_grain(Some(grain(star(256))));
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            let t = std::time::Instant::now();
            let mut i = 0;
            while i < 120 {
                let n = if mix { 1 } else { 8 };
                let batch: Vec<InputPoint> = (i..(i + n).min(120))
                    .map(|j| {
                        let k = j as f32 / 119.0;
                        InputPoint { x: 200.0 + k * 2000.0, y: 600.0 + (k * 9.0).sin() * 300.0, pressure: 1.0 }
                    })
                    .collect();
                live.stroke.add_points(&batch);
                doc.live_update(&mut live);
                i += n;
            }
            doc.live_finish(live);
            t.elapsed().as_secs_f64() * 1000.0
        };
        for mix in [false, true] {
            let cpu = time(false, mix);
            let gpu_ms = time(true, mix);
            eprintln!("笔尖 400 px mix={mix}: CPU {cpu:.1} ms, GPU {gpu_ms:.1} ms, вызовов {}", gpu.draws.load(Ordering::Relaxed));
        }
        paint_core::tip_gpu::set(None);
    }

    /// P0: сколько стоит одна отправка на видеокарту и сколько — сами отпечатки.
    /// Если «одна отправка на 120 точек» в разы дешевле 120 отправок по одной, значит
    /// почти всё время уходит на буферы и синхронное чтение, а не на счёт — и постоянное
    /// жительство плиток в видеопамяти даст тот самый рывок.
    #[test]
    #[ignore = "замер"]
    fn tip_resident_spike() {
        let Some((d, q)) = device() else { return };
        let sampler = tip_sampler(&d);
        let gpu = Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        };
        let time = |gpu_on: bool, mix: bool, size: f32, per_update: usize| -> (f64, u32) {
            paint_core::tip_gpu::set(if gpu_on { Some(Arc::new(gpu.clone())) } else { None });
            let mut doc = Document::new(2400, 1200);
            let mut p = params(mix);
            p.size = size;
            let mut stroke = Stroke::new(p);
            stroke.set_grain(Some(grain(star(256))));
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            let before = gpu.draws.load(Ordering::Relaxed);
            let total = 120;
            let t = std::time::Instant::now();
            let mut i = 0;
            while i < total {
                let n = per_update.min(total - i);
                let batch: Vec<InputPoint> = (i..i + n)
                    .map(|j| {
                        let k = j as f32 / (total - 1) as f32;
                        InputPoint { x: 200.0 + k * 2000.0, y: 600.0 + (k * 9.0).sin() * 300.0, pressure: 1.0 }
                    })
                    .collect();
                live.stroke.add_points(&batch);
                doc.live_update(&mut live);
                i += n;
            }
            doc.live_finish(live);
            (t.elapsed().as_secs_f64() * 1000.0, gpu.draws.load(Ordering::Relaxed) - before)
        };
        for mix in [false, true] {
            for size in [400.0f32, 800.0] {
                for per in [1usize, 8, 120] {
                    let (cpu, _) = time(false, mix, size, per);
                    let (gpu_ms, calls) = time(true, mix, size, per);
                    eprintln!("mix={mix} size {size} по {per} точек: CPU {cpu:.1} ms, GPU {gpu_ms:.1} ms (отправок {calls})");
                }
            }
        }
        paint_core::tip_gpu::set(None);
    }

    fn vram_cloud(n: usize) -> Arc<Stamp> {
        let mut alpha = vec![0u8; n * n];
        let c = (n as f32 - 1.0) * 0.5;
        let mut seed = 0x1234_5678u32;
        for y in 0..n {
            for x in 0..n {
                let (dx, dy) = (x as f32 - c, y as f32 - c);
                let r = (dx * dx + dy * dy).sqrt() / c;
                let th = dy.atan2(dx);
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let k = ((seed >> 16) & 0xff) as f32 / 255.0;
                let edge = 0.78 + 0.16 * (th * 7.0).sin() * (th * 3.0).cos() + 0.06 * k;
                let a = ((edge - r) * 3.2).clamp(0.0, 1.0);
                alpha[y * n + x] = (a * 255.0 + 0.5) as u8;
            }
        }
        Arc::new(Stamp::new(n, n, alpha, None))
    }

    fn vram_params(size: f32, wet: bool, mix: bool) -> BrushParams {
        let mut p = BrushParams::default();
        p.size = size;
        p.spacing = 0.07;
        p.density = 1.0;
        p.hardness = 1.0;
        p.density_by_pressure = true;
        p.size_by_pressure = true;
        if wet {
            let mut w = paint_core::wetedge::WetEdge::default();
            w.width = 3.82;
            w.strength = 0.31;
            w.darken = 0.07;
            w.saturation = 0.18;
            p.wet = Some(w);
        }
        if mix {
            p.mix = Some(paint_core::mix::MixParams::new(0.36, 0.0, 0.0));
        }
        p
    }

    fn vram_params_water(size: f32, wet: bool, blur_only: bool) -> BrushParams {
        let mut p = vram_params(size, wet, true);
        let m = p.mix.as_mut().unwrap();
        m.blur = true;
        m.blur_only = blur_only;
        m.blur_width = 0.5;
        p
    }

    fn vram_params_xiaop(size: f32, wet: bool, blur: bool) -> BrushParams {
        let mut p = vram_params(size, wet, true);
        let m = p.mix.as_mut().unwrap();
        m.mode = paint_core::mix::MixMode::Xiaop;
        m.blur = blur;
        p
    }

    fn vram_gpu() -> Option<Gpu> {
        let Some((d, q)) = device() else { return None };
        let sampler = tip_sampler(&d);
        Some(Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        })
    }

    /// Один штрих кистью-картинкой; возвращает время обновлений (сек) и итоговые плитки слоя.
    fn vram_stroke(size: f32, wet: bool, mix: bool, pts: usize, w: u32, h: u32) -> (f64, Vec<[u16; 4]>) {
        vram_stroke_p(vram_params(size, wet, mix), size, pts, w, h)
    }

    fn vram_stroke_p(params: BrushParams, size: f32, pts: usize, w: u32, h: u32) -> (f64, Vec<[u16; 4]>) {
        paint_core::stroke::set_mix_chunk_for_tests(usize::MAX, usize::MAX);
        let mut doc = Document::new(w, h);
        if params.mix.as_ref().is_some_and(|m| m.blur_only) {
            // «Размытие» только размывает уже нарисованное: заполняем холст узором
            let mut seed = 0x1234_5678u32;
            for ty in 0..((h + 63) / 64) as i32 {
                for tx in 0..((w + 63) / 64) as i32 {
                    let mut t = Tile::filled([0u16; 4]);
                    for i in 0..TILE_LEN {
                        let gx = tx * 64 + (i % 64) as i32;
                        let gy = ty * 64 + (i / 64) as i32;
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        let a = 18000u16 + ((seed >> 16) % 8000) as u16;
                        let r = (a as u32 * ((gx * 37 + gy * 91) % 1000) as u32 / 1000) as u16;
                        let g = (a as u32 * ((gx * 53 + gy * 29 + 300) % 1000) as u32 / 1000) as u16;
                        let b = (a as u32 * ((gx * 13 + gy * 67 + 600) % 1000) as u32 / 1000) as u16;
                        t.0[i] = [r, g, b, a];
                    }
                    doc.layers[0].pixels.tiles.insert((tx, ty), t);
                }
            }
        }
        let mut stroke = Stroke::new(params);
        stroke.set_grain(Some(grain(vram_cloud(if size > 1000.0 { 512 } else { 128 }))));
        stroke.set_bounds(w as i32, h as i32);
        let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
        let mut upd = 0.0;
        for i in 0..pts {
            let t = i as f32 / (pts.max(2) - 1) as f32;
            let p = InputPoint {
                x: w as f32 * 0.08 + t * w as f32 * 0.84,
                y: h as f32 * 0.5 + (t * 6.0).sin() * h as f32 * 0.12,
                pressure: 1.0,
            };
            let t1 = std::time::Instant::now();
            live.stroke.add_point(p);
            let _ = doc.live_update(&mut live);
            upd += t1.elapsed().as_secs_f64();
        }
        let tf = std::time::Instant::now();
        doc.live_finish(live);
        upd += tf.elapsed().as_secs_f64();
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                out.push(doc.layers[0].pixels.get(x, y));
            }
        }
        (upd, out)
    }

    /// Акварельное размытие и «小p» на видеокарте дают тот же результат, что и путь на процессоре.
    #[test]
    fn vram_blur_xiaop_matches_cpu() {
        let Some(gpu) = vram_gpu() else { return };
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        let mut cases: Vec<(&str, BrushParams)> = vec![
            ("water", vram_params_water(300.0, true, false)),
            ("water_suh", vram_params_water(300.0, false, false)),
            ("water_d55", vram_params_water(300.0, false, false)),
            ("blur_only", vram_params_water(300.0, false, true)),
            ("blur_only_wet", vram_params_water(300.0, true, true)),
            ("blur_only_d55", vram_params_water(300.0, false, true)),
            ("xiaop", vram_params_xiaop(300.0, false, false)),
            ("xiaop_wet", vram_params_xiaop(300.0, true, false)),
            ("xiaop_blur", vram_params_xiaop(300.0, false, true)),
            ("xiaop_blur_wet", vram_params_xiaop(300.0, true, true)),
        ];
        for p in cases.iter_mut().filter(|(l, _)| l.ends_with("_d55")) {
            p.1.density = 0.55;
        }
        for (label, params) in cases {
            std::env::set_var("PAINT_TIP_RESIDENT", "1");
            let before = gpu.draws.load(Ordering::Relaxed);
            let (_, got) = vram_stroke_p(params.clone(), 300.0, 24, 900, 600);
            let used = gpu.draws.load(Ordering::Relaxed) > before;
            std::env::set_var("PAINT_TIP_RESIDENT", "0");
            let (_, want) = vram_stroke_p(params, 300.0, 24, 900, 600);
            std::env::remove_var("PAINT_TIP_RESIDENT");
            assert!(used, "видеопуть не включился ({label})");
            let mut worst = 0i32;
            let mut ndiff = 0usize;
            let mut nonzero = 0usize;
            let mut worst_at: Option<(usize, [u16; 4], [u16; 4])> = None;
            for (i, (a, b)) in got.iter().zip(&want).enumerate() {
                let d = (0..4).map(|c| (a[c] as i32 - b[c] as i32).abs()).max().unwrap_or(0);
                if b[3] > 0 {
                    nonzero += 1;
                }
                if d > 0 {
                    ndiff += 1;
                }
                if d > worst {
                    worst = d;
                    worst_at = Some((i, *a, *b));
                }
            }
            eprintln!("vram {label}: худшая разница {worst}, отличий {ndiff}/{nonzero}, worst={worst_at:?}");
            assert!(nonzero > 1000, "штрих не нарисован ({label})");
            let tol = if label.contains("wet") { 24 } else { 4 };
            assert!(worst <= tol, "{label}: разница {worst}");
        }
        paint_core::tip_gpu::set(None);
    }

    /// Видеопамятный смешивающий штрих даёт тот же результат, что и путь на процессоре.
    #[test]
    fn vram_mix_matches_cpu() {
        let Some(gpu) = vram_gpu() else { return };
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        for (wet, mix) in [(false, true), (true, false), (true, true)] {
            std::env::set_var("PAINT_TIP_RESIDENT", "1");
            let before = gpu.draws.load(Ordering::Relaxed);
            let (_, got) = vram_stroke(300.0, wet, mix, 40, 900, 600);
            let used = gpu.draws.load(Ordering::Relaxed) > before;
            std::env::set_var("PAINT_TIP_RESIDENT", "0");
            let (_, want) = vram_stroke(300.0, wet, mix, 40, 900, 600);
            std::env::remove_var("PAINT_TIP_RESIDENT");
            assert!(used, "видеопуть не включился (wet={wet} mix={mix})");
            let mut worst = 0i32;
            let mut ndiff = 0usize;
            let mut nonzero = 0usize;
            for (a, b) in got.iter().zip(&want) {
                let mut d = 0i32;
                for c in 0..4 {
                    d = d.max((a[c] as i32 - b[c] as i32).abs());
                }
                if b[3] > 0 {
                    nonzero += 1;
                }
                if d > 0 {
                    ndiff += 1;
                }
                worst = worst.max(d);
            }
            eprintln!("vram wet={wet} mix={mix}: худшая разница {worst}, отличий {ndiff}/{nonzero} (пикселей краски)");
            assert!(nonzero > 1000, "штрих не нарисован (wet={wet} mix={mix})");
            assert!(worst <= 6, "wet={wet} mix={mix}: разница {worst}");
        }
        paint_core::tip_gpu::set(None);
    }

    #[test]
    fn vram_fused_live_flush_matches_cpu() {
        let Some(gpu) = vram_gpu() else { return };
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        for (size, w, h) in [(300.0f32, 900u32, 600u32), (80.0, 420, 320)] {
            let run = |on_gpu: bool| {
                if on_gpu {
                    std::env::set_var("PAINT_TIP_RESIDENT", "1");
                } else {
                    std::env::set_var("PAINT_TIP_RESIDENT", "0");
                }
                paint_core::stroke::set_mix_chunk_for_tests(usize::MAX, usize::MAX);
                let mut doc = Document::new(w, h);
                let mut p = vram_params(size, false, true);
                p.hardness = 1.0;
                p.spacing = 0.1;
                p.density = 1.0;
                let mut stroke = Stroke::new(p);
                stroke.set_grain(Some(grain(vram_cloud(128))));
                stroke.set_bounds(w as i32, h as i32);
                let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
                for i in 0..46 {
                    let t = i as f32 / 45.0;
                    let pt = InputPoint {
                        x: w as f32 * 0.1 + t * w as f32 * 0.8,
                        y: h as f32 * 0.5 + (t * 5.0).sin() * h as f32 * 0.16,
                        pressure: 0.35 + 0.65 * ((t * 3.0).sin().abs()),
                    };
                    live.stroke.add_point(pt);
                    let _ = doc.live_update(&mut live);
                    let _ = doc.flush_live_vram(&mut live);
                }
                doc.live_finish(live);
                let mut out = Vec::with_capacity((w * h) as usize);
                for y in 0..h as i32 {
                    for x in 0..w as i32 {
                        out.push(doc.layers[0].pixels.get(x, y));
                    }
                }
                out
            };
            let before = gpu.draws.load(Ordering::Relaxed);
            let got = run(true);
            let used = gpu.draws.load(Ordering::Relaxed) > before;
            let want = run(false);
            std::env::remove_var("PAINT_TIP_RESIDENT");
            assert!(used, "видеопуть не включился (size={size})");
            let mut worst = 0i32;
            let mut ndiff = 0usize;
            let mut nonzero = 0usize;
            for (a, b) in got.iter().zip(&want) {
                let mut d = 0i32;
                for c in 0..4 {
                    d = d.max((a[c] as i32 - b[c] as i32).abs());
                }
                if b[3] > 0 {
                    nonzero += 1;
                }
                if d > 0 {
                    ndiff += 1;
                }
                worst = worst.max(d);
            }
            eprintln!("fused live size={size}: худшая разница {worst}, отличий {ndiff}/{nonzero}");
            assert!(nonzero > 1000, "штрих не нарисован (size={size})");
            assert!(worst <= 6, "fused live size={size}: разница {worst}");
        }
        paint_core::tip_gpu::set(None);
    }

    /// Замер: видеопамятные пути смешивания/размытия/«小p» против процессора,
    /// сценарий совпадает с `paint-core/tests/mix_blur_probe.rs` (3000×1400, 40 точек, облако 512).
    #[test]
    #[ignore = "замер"]
    fn vram_mix_blur_bench() {
        use paint_core::mix::{MixMode, MixParams};
        let Some(gpu) = vram_gpu() else { return };
        let make_params = |size: f32, kind: &str| -> BrushParams {
            let mut p = BrushParams::default();
            p.size = size;
            p.spacing = 0.07;
            p.density = 1.0;
            p.hardness = 1.0;
            p.density_by_pressure = true;
            p.size_by_pressure = true;
            let with_wet = matches!(kind, "смеш+влажн" | "акварель+влажн" | "小p+влажн" | "小p+blur+влажн");
            if with_wet {
                let mut w = paint_core::wetedge::WetEdge::default();
                w.width = 3.82;
                w.strength = 0.31;
                w.darken = 0.07;
                w.saturation = 0.18;
                p.wet = Some(w);
            }
            match kind {
                "смеш" => p.mix = Some(MixParams::new(0.36, 0.0, 0.0)),
                "смеш+влажн" => p.mix = Some(MixParams::new(0.36, 0.0, 0.0)),
                "акварель" | "акварель+влажн" => p.mix = Some(MixParams { blur: true, ..MixParams::new(0.36, 0.0, 0.0) }),
                "размытие" => p.mix = Some(MixParams { blur: true, blur_only: true, ..MixParams::new(0.36, 0.0, 0.0) }),
                "小p" => p.mix = Some(MixParams { mode: MixMode::Xiaop, ..MixParams::new(0.36, 0.0, 0.0) }),
                "小p+влажн" => p.mix = Some(MixParams { mode: MixMode::Xiaop, ..MixParams::new(0.36, 0.0, 0.0) }),
                "小p+blur" => p.mix = Some(MixParams { mode: MixMode::Xiaop, blur: true, ..MixParams::new(0.36, 0.0, 0.0) }),
                "小p+blur+влажн" => p.mix = Some(MixParams { mode: MixMode::Xiaop, blur: true, ..MixParams::new(0.36, 0.0, 0.0) }),
                _ => {}
            }
            p
        };
        let run = |size: f32, kind: &str, points: usize, gpu_on: bool| -> (f64, f64, u64) {
            if gpu_on {
                std::env::set_var("PAINT_TIP_RESIDENT", "1");
            } else {
                std::env::set_var("PAINT_TIP_RESIDENT", "0");
            }
            paint_core::stroke::set_mix_chunk_for_tests(usize::MAX, usize::MAX);
            paint_core::prof::reset();
            let mut doc = Document::new(3000, 1400);
            if kind == "размытие" {
                // «Размытие» имеет смысл только по уже нарисованному: заполняем холст узором
                let mut seed = 0x1234_5678u32;
                for ty in 0..22 {
                    for tx in 0..47 {
                        let mut t = Tile::filled([0u16; 4]);
                        for i in 0..4096 {
                            let gx = tx * 64 + (i % 64) as i32;
                            let gy = ty * 64 + (i / 64) as i32;
                            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                            let a = 18000u16 + ((seed >> 16) % 8000) as u16;
                            let r = (a as u32 * ((gx * 37 + gy * 91) % 1000) as u32 / 1000) as u16;
                            let g = (a as u32 * ((gx * 53 + gy * 29 + 300) % 1000) as u32 / 1000) as u16;
                            let b = (a as u32 * ((gx * 13 + gy * 67 + 600) % 1000) as u32 / 1000) as u16;
                            t.0[i] = [r, g, b, a];
                        }
                        doc.layers[0].pixels.tiles.insert((tx, ty), t);
                    }
                }
            }
            let mut stroke = Stroke::new(make_params(size, kind));
            stroke.set_grain(Some(grain(vram_cloud(512))));
            stroke.set_bounds(3000, 1400);
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            let (mut add, mut upd) = (0.0, 0.0);
            for i in 0..points {
                let t = i as f32 / (points - 1) as f32;
                let pt = InputPoint { x: 250.0 + t * 2400.0, y: 700.0 + (t * 6.0).sin() * 160.0, pressure: 1.0 };
                let t0 = std::time::Instant::now();
                live.stroke.add_points(&[pt]);
                add += t0.elapsed().as_secs_f64();
                let t1 = std::time::Instant::now();
                let _ = doc.live_update(&mut live);
                upd += t1.elapsed().as_secs_f64();
            }
            let t2 = std::time::Instant::now();
            doc.live_finish(live);
            upd += t2.elapsed().as_secs_f64();
            let mut sum = 0u64;
            for t in doc.layer(&[0]).map(|l| &l.pixels.tiles).into_iter().flatten().map(|(_, t)| t) {
                for px in t.0.iter() {
                    sum = sum.wrapping_add(px[3] as u64);
                }
            }
            if std::env::var_os("BENCH_PROF").is_some() {
                let ms = paint_core::prof::ms();
                let parts: Vec<String> = paint_core::prof::NAMES.iter().zip(ms.iter()).map(|(n, v)| format!("{n}={v:.2}")).collect();
                eprintln!("PROF {kind} {size} gpu={gpu_on} calls={} {}", paint_core::prof::calls(), parts.join(" "));
            }
            (add * 1000.0 / points as f64, upd * 1000.0 / points as f64, sum)
        };
        let kinds = ["смеш", "смеш+влажн", "акварель", "акварель+влажн", "размытие", "小p", "小p+влажн", "小p+blur", "小p+blur+влажн"];
        // прогрев видеоконвейеров (создание пайплайнов и буферов)
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        let _ = run(300.0, "акварель", 3, true);
        let _ = run(300.0, "小p+blur", 3, true);
        let sizes: Vec<f32> = match std::env::var("BENCH_ONLY_SIZE").ok().and_then(|x| x.parse::<f32>().ok()) {
            Some(x) => vec![x],
            None => vec![300.0, 800.0, 2500.0],
        };
        let only_gpu = std::env::var_os("BENCH_GPU_ONLY").is_some();
        let flt = std::env::var("BENCH_FILTER").unwrap_or_default();
        for size in sizes {
            for kind in kinds {
                if !flt.is_empty() && !kind.contains(&flt) {
                    continue;
                }
                let (ca, cu) = if only_gpu {
                    (0.0, 0.0)
                } else {
                    paint_core::tip_gpu::set(None);
                    let t0 = std::time::Instant::now();
                    let (a, u, cs) = run(size, kind, 40, false);
                    let _ = t0;
                    eprintln!("CPU {kind:16} {size:5.0}: add {a:6.2} ms, update {u:6.2} ms, шаг {:6.2} ms, sum={cs}", a + u);
                    (a, u)
                };
                paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
                let (a, u, gs) = run(size, kind, 40, true);
                paint_core::tip_gpu::set(None);
                let cpu_step = ca + cu;
                let ratio = if cpu_step > 0.0 { cpu_step / (a + u) } else { 0.0 };
                eprintln!("GPU {kind:16} {size:5.0}: add {a:6.2} ms, update {u:6.2} ms, шаг {:6.2} ms, sum={gs} | CPU {cpu_step:6.2} ms, ускорение ×{ratio:5.2}", a + u);
            }
        }
        std::env::remove_var("PAINT_TIP_RESIDENT");
    }

    /// Большой отпечаток (≈2500 px) на широком ходе: сверить GPU и CPU по пикселям.
    #[test]
    #[ignore = "диагностика"]
    fn vram_big_parity_dbg() {
        use paint_core::mix::{MixMode, MixParams};
        let Some(gpu) = vram_gpu() else { return };
        let make = |kind: &str| -> BrushParams {
            let mut p = BrushParams::default();
            p.size = 2500.0;
            p.spacing = 0.07;
            p.density = 1.0;
            p.hardness = 1.0;
            p.density_by_pressure = true;
            p.size_by_pressure = true;
            if kind.contains("wet") {
                let mut w = paint_core::wetedge::WetEdge::default();
                w.width = 3.82;
                w.strength = 0.31;
                w.darken = 0.07;
                w.saturation = 0.18;
                p.wet = Some(w);
            }
            p.mix = Some(match kind {
                "xiaop" | "xiaop_wet" => MixParams { mode: MixMode::Xiaop, ..MixParams::new(0.36, 0.0, 0.0) },
                "water" | "water_wet" => MixParams { blur: true, ..MixParams::new(0.36, 0.0, 0.0) },
                _ => MixParams { mode: MixMode::Xiaop, blur: true, ..MixParams::new(0.36, 0.0, 0.0) },
            });
            p
        };
        let run = |kind: &str, gpu_on: bool| -> Vec<[u16; 4]> {
            if gpu_on {
                std::env::set_var("PAINT_TIP_RESIDENT", "1");
            } else {
                std::env::set_var("PAINT_TIP_RESIDENT", "0");
            }
            paint_core::stroke::set_mix_chunk_for_tests(usize::MAX, usize::MAX);
            let mut doc = Document::new(3000, 1400);
            let mut st = Stroke::new(make(kind));
            st.set_grain(Some(grain(vram_cloud(512))));
            st.set_bounds(3000, 1400);
            let mut live = LiveStroke::new(vec![0], st, [30, 60, 200]);
            for i in 0..16 {
                let t = i as f32 / 15.0;
                live.stroke.add_points(&[InputPoint { x: 250.0 + t * 2400.0, y: 700.0 + (t * 6.0).sin() * 160.0, pressure: 1.0 }]);
                let _ = doc.live_update(&mut live);
            }
            doc.live_finish(live);
            let mut out = Vec::with_capacity(3000 * 1400);
            for y in 0..1400 {
                for x in 0..3000 {
                    out.push(doc.layers[0].pixels.get(x, y));
                }
            }
            out
        };
        for kind in ["xiaop", "xiaop_wet", "xiaop_blur", "xiaop_blur_wet", "water", "water_wet"] {
            let before = gpu.draws.load(Ordering::Relaxed);
            paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
            let got = run(kind, true);
            let used = gpu.draws.load(Ordering::Relaxed) > before;
            paint_core::tip_gpu::set(None);
            let want = run(kind, false);
            let mut hist = [0usize; 6];
            let mut worst = 0i32;
            let mut at = (0, 0);
            let mut nz = 0usize;
            for (i, (a, b)) in got.iter().zip(&want).enumerate() {
                if b[3] > 0 {
                    nz += 1;
                }
                let mut d = 0i32;
                for c in 0..4 {
                    d = d.max((a[c] as i32 - b[c] as i32).abs());
                }
                if d > 0 {
                    hist[(d as usize).min(5)] += 1;
                }
                if d > worst {
                    worst = d;
                    at = ((i % 3000) as i32, (i / 3000) as i32);
                }
            }
            let wa = got[(at.1 * 3000 + at.0) as usize];
            let wb = want[(at.1 * 3000 + at.0) as usize];
            eprintln!("{kind}: gpu={used} worst={worst} at={at:?} got={wa:?} want={wb:?} hist<=0..>=5={hist:?} painted={nz}");
        }
        let _ = gpu;
        std::env::remove_var("PAINT_TIP_RESIDENT");
    }

    /// Шейдер влажного края на видеокарте повторяет `wet_preview_into` на процессоре.
    #[test]
    fn vram_preview_matches_cpu() {
        let Some(gpu) = vram_gpu() else { return };
        let keys: Vec<Key> = (-1..=1).flat_map(|y| (-1..=1).map(move |x| (x, y))).collect();
        let mut seed = 0x9e37_79b9u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as u16
        };
        let mut paint: HashMap<Key, Tile<Px>> = HashMap::new();
        let mut base: HashMap<Key, Tile<Px>> = HashMap::new();
        let mut cov = paint_core::tile::MaskMap::new();
        for k in &keys {
            let mut tp = Tile::filled([0u16; 4]);
            let mut tb = Tile::filled([0u16; 4]);
            let mut tc = Tile::filled(0u16);
            for i in 0..4096 {
                let lx = i % 64;
                let ly = i / 64;
                let gx = k.0 * 64 + lx as i32;
                let gy = k.1 * 64 + ly as i32;
                let d = ((gx * gx + gy * gy) as f32).sqrt();
                let a = ((300.0 - d) / 60.0).clamp(0.0, 1.0);
                let a_q = (a * 32768.0) as u16;
                if a_q > 0 {
                    let alpha = (0.4 + (rnd() % 60) as f32 / 100.0) * 32768.0;
                    let r = ((rnd() % 200) as f32 / 200.0 * 32768.0).min(alpha) as u16;
                    let g = ((rnd() % 200) as f32 / 200.0 * 32768.0).min(alpha) as u16;
                    let b = ((rnd() % 200) as f32 / 200.0 * 32768.0).min(alpha) as u16;
                    tp.0[i] = [r, g, b, alpha as u16];
                    let ba = ((rnd() % 100) as f32 / 100.0) * 32768.0;
                    tb.0[i] = [((rnd() as u32 * 100 / 65536).min(32768).min(ba as u32)) as u16, 10000, 20000, ba as u16];
                    tc.0[i] = a_q;
                }
            }
            paint.insert(*k, tp);
            base.insert(*k, tb);
            cov.tiles.insert(*k, tc);
        }
        let wet = paint_core::wetedge::WetEdge { on: true, width: 3.82, strength: 0.31, softness: 0.0, darken: 0.07, saturation: 0.18, solid: false };
        assert!(gpu.vram_begin(16));
        let ks: Vec<Key> = keys.clone();
        let ps: Vec<Option<&Tile<Px>>> = ks.iter().map(|k| paint.get(k)).collect();
        let bs: Vec<Option<&Tile<Px>>> = ks.iter().map(|k| base.get(k)).collect();
        assert!(gpu.vram_put(&ks, &ps, &bs));
        let cs: Vec<&Tile<u16>> = ks.iter().map(|k| cov.tiles.get(k).unwrap()).collect();
        assert!(gpu.vram_put_cov(&ks, &cs));
        let mut jobs: Vec<VramJob> = vec![VramJob { key: (0, 0), dabs: Vec::new(), hit: false }];
        let vw = VramWet { edge_d: wet.edge_distance(), wet01: wet.wet01(), darken: wet.darken, saturation: wet.saturation };
        assert!(gpu.vram_preview(&mut jobs, vw));
        let mut out = HashMap::new();
        assert!(gpu.vram_flush(&[(0, 0)], &[true], &mut out));
        let got = &out[&(0, 0)];
        let mut want = paint[&(0, 0)].clone();
        let hit = paint_core::layer::wet_preview_into(&mut want, base.get(&(0, 0)), (0, 0), &cov, &wet, paint_core::wetedge::Phase::Preview, None);
        let mut worst = 0i32;
        let mut ndiff = 0usize;
        let mut first = None;
        for i in 0..4096 {
            let d = (0..4).map(|c| (got.0[i][c] as i32 - want.0[i][c] as i32).abs()).max().unwrap_or(0);
            if d > 0 {
                ndiff += 1;
                if first.is_none() {
                    first = Some((i, got.0[i], want.0[i], paint[&(0, 0)].0[i]));
                }
            }
            worst = worst.max(d);
        }
        eprintln!("vram_preview: худшая разница {worst}, отличий {ndiff}, hit CPU={hit} GPU={} first={first:?}", jobs[0].hit);
        gpu.vram_end();
        assert!(worst <= 1, "разница {worst}");
    }

    /// Замер: видеопамятный путь против процессорного на больших кистях.
    #[test]
    #[ignore = "замер"]
    fn vram_mix_bench() {
        let Some(gpu0) = vram_gpu() else { return };
        let gpu = Arc::new(gpu0);
        paint_core::tip_gpu::set(Some(gpu.clone()));
        for (wet, mix, label) in [(false, true, "только смешивание"), (true, true, "смешивание + влажный край"), (true, false, "только влажный край")] {
            for size in [800.0f32, 1500.0, 2500.0] {
                let pts = 12usize;
                std::env::set_var("PAINT_TIP_RESIDENT", "0");
                std::env::set_var("PAINT_VRAM_DEBUG", "1");
                let _ = vram_stroke(size, wet, mix, 3, 3000, 1400);
                let (cpu, a) = vram_stroke(size, wet, mix, pts, 3000, 1400);
                std::env::set_var("PAINT_TIP_RESIDENT", "1");
                let _ = vram_stroke(size, wet, mix, 3, 3000, 1400);
                if std::env::var_os("PAINT_STROKE_PROF").is_some() {
                    paint_core::prof::reset();
                    paint_core::prof::bump_calls();
                    let _ = vram_stroke(size, wet, mix, pts, 3000, 1400);
                    let ms = paint_core::prof::ms();
                    let mut parts = String::new();
                    let calls = paint_core::prof::calls().max(1) as f64;
                    for i in 1..paint_core::prof::N {
                        if ms[i] > 0.0 {
                            parts.push_str(&format!(" {} {:.2}", paint_core::prof::NAMES[i], ms[i] / calls));
                        }
                    }
                    eprintln!("   prof/call: total {:.2} |{}", ms[0] / calls, parts);
                }
                let (gpu_s, b) = vram_stroke(size, wet, mix, pts, 3000, 1400);
                std::env::remove_var("PAINT_VRAM_DEBUG");
                std::env::remove_var("PAINT_TIP_RESIDENT");
                let worst = a.iter().zip(&b).flat_map(|(x, y)| (0..4).map(move |c| (x[c] as i32 - y[c] as i32).abs())).max().unwrap_or(0);
                let mut nd = 0usize; let mut big = 0usize; let mut first: Option<(usize, [u16;4], [u16;4])> = None; for (i,(x,y)) in a.iter().zip(&b).enumerate() { if x != y { nd += 1; let d = (0..4).map(|c| (x[c] as i32 - y[c] as i32).abs()).max().unwrap_or(0); if d > 64 { big += 1; if first.is_none() { first = Some((i, *x, *y)); } } } } if let Some((i,x,y)) = first { let px = i % 3000; let py = i / 3000; eprintln!("   diff nd={}/{} big={} first-big at ({},{}) cpu={:?} gpu={:?}", nd, a.len(), big, px, py, x, y); } else { eprintln!("   diff nd={}/{} big=0", nd, a.len()); } eprintln!("[{label}] size {size:5.0}: CPU {:.2} ms/точка, GPU {:.2} ms/точка, ускорение {:.1}x, худшая разница {worst}", cpu * 1000.0 / pts as f64, gpu_s * 1000.0 / pts as f64, cpu / gpu_s.max(1e-9));
            }
        }
        paint_core::tip_gpu::set(None);
    }

    fn dual_test_gpu() -> Option<Gpu> {
        let (d, q) = device()?;
        let sampler = tip_sampler(&d);
        Some(Gpu {
            device: d,
            queue: q,
            sampler,
            blur_pipes: Arc::default(),
            mask_pipeline: Arc::default(),
            lay_pipeline: Arc::default(),
            draws: Arc::new(AtomicU32::new(0)),
            stamp_cache: Arc::new(Mutex::new(None)),
            resident: Arc::new(Mutex::new(None)),
            sample_pipeline: Arc::default(),
            mix_pipeline: Arc::default(),
            fused_mix_pipeline: Arc::default(),
            chain_lay_pipeline: Arc::default(),
            preview_pipeline: Arc::default(),
            wet_plain_pipeline: Arc::default(),
            cov_pipeline: Arc::default(),
            vram: Arc::new(Mutex::new(None)),
            vram_idle: Arc::new(Mutex::new(None)),
            grain: Arc::default(),
            mask_scratch: Arc::default(),
            grain_fields: Arc::default(),
            pattern: Arc::default(),
        })
    }

    fn draw_dual_case(kind: u8, dual: Option<paint_core::dual::DualParams>) -> Vec<[u16; 4]> {
        use std::sync::Arc;
        let mut doc = Document::new(420, 300);
        let mut bp = BrushParams::default();
        bp.size = 130.0;
        bp.hardness = 1.0;
        bp.spacing = 0.12;
        bp.density = 1.0;
        bp.density_by_pressure = false;
        bp.size_by_pressure = false;
        match kind {
            1 => { bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 2.0, strength: 1.0, softness: 0.0, darken: 0.3, saturation: 0.3, solid: false }); }
            2 => { bp.mix = Some(paint_core::mix::MixParams::new(0.4, 0.2, 0.5)); }
            3 => { let mut m = paint_core::mix::MixParams::new(0.4, 0.2, 0.5); m.mode = paint_core::mix::MixMode::Xiaop; bp.mix = Some(m); }
            4 => {
                bp.mix = Some(paint_core::mix::MixParams::new(0.4, 0.2, 0.5));
                bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 1.0, strength: 1.0, softness: 0.0, darken: 0.15, saturation: 0.15, solid: false });
            }
            5 => {
                let mut m = paint_core::mix::MixParams::new(0.4, 0.2, 0.5);
                m.mode = paint_core::mix::MixMode::Xiaop;
                bp.mix = Some(m);
                bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 1.0, strength: 1.0, softness: 0.0, darken: 0.15, saturation: 0.15, solid: false });
            }
            6 => {
                bp.mix = Some(paint_core::mix::MixParams::new(0.4, 0.2, 0.5));
                bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 1.0, strength: 1.0, softness: 0.0, darken: 0.15, saturation: 0.15, solid: false });
            }
            _ => {}
        }
        let mut stroke = Stroke::new(bp);
        if kind == 6 {
            stroke.set_grain(Some(grain(star(96))));
        }
        // фон с узором, чтобы смешивание/влажный край/小p реально работали
        let mut rgba = vec![[0u8, 0, 0, 255]; 50 * 50];
        for y in 0..50 {
            for x in 0..50 {
                rgba[y * 50 + x] = if (x / 10 + y / 10) % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            }
        }
        stroke.set_pattern(Some(paint_core::pattern::ColorPattern::from_rgba8(50, 50, &rgba)));
        stroke.set_dual(dual);
        let mut live = LiveStroke::new(vec![0], stroke, [0, 255, 0]);
        for i in 0..26 {
            let t = i as f32 / 25.0;
            live.stroke.add_point(InputPoint { x: 60.0 + t * 300.0, y: 150.0, pressure: 1.0 });
            doc.live_update(&mut live);
        }
        doc.live_finish(live);
        let mut out = Vec::with_capacity((doc.width * doc.height) as usize);
        for y in 0..doc.height as i32 {
            for x in 0..doc.width as i32 {
                out.push(doc.layers[0].pixels.get(x, y));
            }
        }
        let _ = Arc::new(());
        out
    }

    #[test]
    fn dual_brush_masks_all_gpu_paths() {
        let Some(gpu) = dual_test_gpu() else { return };
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        paint_core::tip_gpu::set_live_preview(true);
        let base_params = paint_core::dual::DualParams::default();
        for kind in 0..7u8 {
            let before = gpu.draws.load(Ordering::Relaxed);
            let base = draw_dual_case(kind, None);
            let base_draws = gpu.draws.load(Ordering::Relaxed) - before;
            let base_sum: u64 = base.iter().map(|p| p[3] as u64).sum();
            let before2 = gpu.draws.load(Ordering::Relaxed);
            let mut dp = base_params.clone();
            dp.enabled = true;
            dp.mode = paint_core::dual::DualMode::Multiply;
            dp.size_ratio = 0.45;
            dp.hardness = 1.0;
            dp.primary_strength = 1.0;
            dp.secondary_strength = 1.0;
            let cut = draw_dual_case(kind, Some(dp.clone()));
            let cut_draws = gpu.draws.load(Ordering::Relaxed) - before2;
            let cut_sum: u64 = cut.iter().map(|p| p[3] as u64).sum();
            dp.secondary_strength = 0.0;
            let zero = draw_dual_case(kind, Some(dp));
            let zero_sum: u64 = zero.iter().map(|p| p[3] as u64).sum();
            eprintln!("dual kind={kind}: base a={base_sum} draws={base_draws}; cut a={cut_sum} draws={cut_draws}; zero a={zero_sum}");
            assert!(base_draws > 0 && cut_draws > 0, "kind={kind}: GPU path not used");
            assert!(base_sum > 0, "kind={kind}: no paint");
            assert!(cut_sum * 10 < base_sum * 7, "kind={kind}: dual mask did not reduce coverage ({cut_sum} vs {base_sum})");
            // PhotoCraft mask_combine: d = opacity * secondary_strength; d = 0 оставляет первую кисть.
            assert_eq!(zero_sum, base_sum, "kind={kind}: secondary_strength = 0 should keep primary coverage unchanged");
        }
        paint_core::tip_gpu::set_live_preview(false);
        paint_core::tip_gpu::set(None);
    }

    /// Замер требования пользователя: размер 2000 px, шаг 4 % (меньше 5), включено
    /// распознавание смешивания + влажный край, двойная кисть — время одного шага кисти.
    #[test]
    #[ignore = "замер"]
    fn dual_brush_perf_2000_spacing4() {
        let Some(gpu) = dual_test_gpu() else { return };
        paint_core::tip_gpu::set(Some(Arc::new(gpu.clone())));
        paint_core::tip_gpu::set_live_preview(true);
        // прогрев конвейеров и видеопамяти, чтобы не мерить компиляцию шейдеров
        {
            let mut doc = Document::new(512, 512);
            let mut bp = BrushParams::default();
            bp.size = 120.0;
            bp.spacing = 0.04;
            bp.mix = Some(paint_core::mix::MixParams::new(0.4, 0.2, 0.5));
            let mut stroke = Stroke::new(bp);
            let mut dp = paint_core::dual::DualParams::default();
            dp.enabled = true;
            stroke.set_dual(Some(dp));
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            for i in 0..8 {
                live.stroke.add_point(InputPoint { x: 40.0 + i as f32 * 55.0, y: 256.0, pressure: 1.0 });
                doc.live_update(&mut live);
            }
            doc.live_finish(live);
        }
        for &(dual_on, complex, label) in &[
            (false, false, "single plain"),
            (false, true, "single mix+wet"),
            (true, false, "dual plain"),
            (true, true, "dual mix+wet"),
        ] {
            let mut doc = Document::new(3000, 1800);
            let mut bp = BrushParams::default();
            bp.size = 2000.0;
            bp.hardness = 0.8;
            bp.spacing = 0.04;
            bp.density = 1.0;
            bp.density_by_pressure = false;
            bp.size_by_pressure = false;
            if complex {
                bp.mix = Some(paint_core::mix::MixParams::new(0.4, 0.2, 0.5));
                bp.wet = Some(paint_core::wetedge::WetEdge { on: true, width: 1.0, strength: 1.0, softness: 0.0, darken: 0.15, saturation: 0.15, solid: false });
            }
            let mut stroke = Stroke::new(bp);
            if dual_on {
                let mut dp = paint_core::dual::DualParams::default();
                dp.enabled = true;
                dp.mode = paint_core::dual::DualMode::Multiply;
                dp.size_ratio = 0.55;
                dp.hardness = 0.8;
                stroke.set_dual(Some(dp));
            }
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            let before = gpu.draws.load(Ordering::Relaxed);
            let mut times = Vec::new();
            for i in 0..20 {
                let k = i as f32 / 19.0;
                live.stroke.add_point(InputPoint { x: 500.0 + k * 2000.0, y: 900.0 + (k * 3.0).sin() * 150.0, pressure: 1.0 });
                let t = std::time::Instant::now();
                doc.live_update(&mut live);
                times.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            let finish = std::time::Instant::now();
            doc.live_finish(live);
            let finish_ms = finish.elapsed().as_secs_f64() * 1000.0;
            let draws = gpu.draws.load(Ordering::Relaxed) - before;
            let mut sorted = times.clone();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let median = sorted[sorted.len() / 2];
            let p90 = sorted[(sorted.len() * 9) / 10];
            let worst = *sorted.last().unwrap();
            eprintln!("dual perf [{label}] size=2000 spacing=4%: median {median:.2} ms, p90 {p90:.2} ms, worst {worst:.2} ms, finish {finish_ms:.2} ms, gpu draws {draws}");
            assert!(draws > 0, "{label}: GPU path not used");
        }
        paint_core::tip_gpu::set_live_preview(false);
        paint_core::tip_gpu::set(None);
    }
}

