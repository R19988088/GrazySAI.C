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
use paint_core::adjust::{CmykScreen, Halftone, HalftoneShape, LineArt, LineArtBlend};
use paint_core::document::{GpuOp, GpuStack};
use paint_core::tile::{Key, TILE};
use paint_core::Document;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

const SHADER: &str = r#"
struct E { slot: u32, mode: u32, op: f32, pad: u32, kx: u32, ky: u32 };
struct P { bg: vec4<f32>, one: f32, pages: u32, isolate: u32, positive: u32, la_has: u32, la_param: u32, pad1: u32, coeff: vec4<f32> };
@group(0) @binding(0) var atlas: texture_2d_array<u32>;
@group(0) @binding(1) var<storage, read> entries: array<E>;
@group(0) @binding(2) var<uniform> p: P;
@group(0) @binding(3) var<storage, read> lut: array<u32>;
@group(0) @binding(4) var<storage, read> curve_lut: array<u32>;
@group(0) @binding(5) var<storage, read> fx: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read> fields: array<f32>;
@group(0) @binding(7) var<storage, read_write> padded: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read_write> field_out: array<f32>;
@group(0) @binding(9) var<storage, read> job: array<u32>;
@group(0) @binding(10) var<storage, read> taps: array<vec4<f32>>;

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
const FX_PI: f32 = 3.1415927;
fn fract01(v: f32) -> f32 { return v - floor(v); }
fn ink_strength_s(ink: f32, amount: f32) -> f32 {
    if (amount >= 0.0) {
        let base = clamp(ink, 0.0, 1.0);
        return base + (1.0 - base) * (amount * (1.0 - base * 0.35));
    }
    return clamp(ink, 0.0, 1.0) * (1.0 + amount);
}
fn cmyk_dot_s(x: f32, y: f32, sn: f32, cs: f32, cell_size: f32, ink_in: f32) -> f32 {
    let ink = clamp(ink_in, 0.0, 1.0);
    if (ink <= 0.0) { return 0.0; }
    let rx = x * cs - y * sn;
    let ry = x * sn + y * cs;
    let cell = max(cell_size, 1.0);
    let cx = fract01(rx / cell) - 0.5;
    let cy = fract01(ry / cell) - 0.5;
    let radius = sqrt(ink) * 0.62;
    let dist = sqrt(cx * cx + cy * cy);
    let edge = radius + 0.055;
    if (dist <= radius) { return 1.0; }
    if (dist >= edge) { return 0.0; }
    let t = (dist - radius) / (edge - radius);
    return 1.0 - t * t * (3.0 - 2.0 * t);
}
fn cmyk_eval(rgb: vec3<f32>, x: i32, y: i32, base: u32) -> vec3<f32> {
    let q0 = fx[base];
    let q1 = fx[base + 1u];
    let q2 = fx[base + 2u];
    let q3 = fx[base + 3u];
    let posx = f32(x) + 0.5;
    let posy = f32(y) + 0.5;
    let rg = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let cmy = vec3<f32>(1.0 - rg.r, 1.0 - rg.g, 1.0 - rg.b);
    var k = min(min(cmy.r, cmy.g), cmy.b);
    let denom = max(1.0 - k, 1e-4);
    let co = vec3<f32>(
        ink_strength_s((cmy.r - k) / denom, q3.x),
        ink_strength_s((cmy.g - k) / denom, q3.y),
        ink_strength_s((cmy.b - k) / denom, q3.z),
    );
    k = ink_strength_s(clamp(k, 0.0, 1.0), q3.w);
    let cc = cmyk_dot_s(posx - 1.0, posy - 1.0, q1.x, q1.y, q0.x, co.r);
    let mm = cmyk_dot_s(posx + 1.0, posy - 1.0, q1.z, q1.w, q0.x, co.g);
    let yy = cmyk_dot_s(posx - 1.0, posy + 1.0, q2.x, q2.y, q0.x, co.b);
    let kk = cmyk_dot_s(posx + 1.0, posy + 1.0, q2.z, q2.w, q0.y, k);
    let paper = vec3<f32>(
        (1.0 - cc * 0.92) * (1.0 - kk * 0.94),
        (1.0 - mm * 0.90) * (1.0 - kk * 0.94),
        (1.0 - yy * 0.86) * (1.0 - kk * 0.94),
    );
    return clamp(rg + (clamp(paper, vec3<f32>(0.0), vec3<f32>(1.0)) - rg) * 0.86, vec3<f32>(0.0), vec3<f32>(1.0));
}
fn cell_noise_s(x: i32, y: i32) -> f32 {
    var h = (u32(x) * 0x8da6b343u) ^ (u32(y) * 0xd8163841u) ^ 0x9e3779b9u;
    h = h ^ (h >> 15u);
    h = h * 0x2c1b3c6du;
    h = h ^ (h >> 12u);
    return f32(h & 0xffffu) / 65536.0;
}
fn shape_distance_s(shape: u32, dx: f32, dy: f32, area: f32, period: f32) -> f32 {
    let ax = abs(dx);
    let ay = abs(dy);
    let frac_1_sqrt_2 = 0.70710678;
    switch shape {
        case 0u: { return sqrt(dx * dx + dy * dy) - period * sqrt(area / FX_PI); }
        case 1u: { return (ax + ay - period * sqrt(area * 0.5)) * frac_1_sqrt_2; }
        case 2u: {
            let r = period * sqrt(area / FX_PI);
            let a = r * 1.4;
            let b = r * 0.7;
            return (sqrt((dx * dx) / (a * a) + (dy * dy) / (b * b)) - 1.0) * b;
        }
        case 3u: { return max(ax, ay) - period * sqrt(area) * 0.5; }
        case 4u: { return min(ax, ay) - period * (1.0 - sqrt(1.0 - area)) * 0.5; }
        default: { return ay - period * area * 0.5; }
    }
}
fn halftone_dot_s(tone: f32, x: i32, y: i32, axis: u32, base: u32) -> f32 {
    let p0 = fx[base];
    let p1 = fx[base + 1u];
    let p2 = fx[base + 2u];
    let p3 = fx[base + 3u];
    let p4 = fx[base + 4u];
    var sn = p4.x;
    var cs = p4.y;
    if (axis == 0u) { sn = p3.x; cs = p3.y; }
    if (axis == 1u) { sn = p3.z; cs = p3.w; }
    let period = p0.x;
    let jitter = p0.y;
    let contrast = p0.z;
    let brightness = p0.w;
    let u = f32(x) * cs + f32(y) * sn;
    let v = f32(y) * cs - f32(x) * sn;
    let iu = floor(u / period);
    let iv = floor(v / period);
    let fu = u - iu * period;
    let fv = v - iv * period;
    let cellx = i32(iu);
    let celly = i32(iv);
    let ox = (cell_noise_s(cellx, celly) - 0.5) * jitter * period;
    let oy = (cell_noise_s(cellx + 7919, celly + 104729) - 0.5) * jitter * period;
    let dx = fu - 0.5 * period - ox;
    let dy = fv - 0.5 * period - oy;
    var t = clamp((tone - 0.5) * (1.0 + contrast) + 0.5 + brightness, 0.0, 1.0);
    let white = p1.x;
    let black = p1.y;
    if (t >= 1.0 - white) { t = 1.0; } else if (t <= black) { t = 0.0; }
    let area = clamp((1.0 - t) * p1.z, 0.0, 1.0);
    let cell_area = period * period;
    let ax = abs(dx);
    let ay = abs(dy);
    if (area <= p1.w) {
        let sd = shape_distance_s(u32(p2.x), dx, dy, max(area, 1e-4), period);
        return min(clamp(0.5 - sd, 0.0, 1.0), area * cell_area);
    }
    let paper = 1.0 - area;
    let r = period * sqrt(paper / FX_PI);
    let cx = ax - 0.5 * period;
    let cy = ay - 0.5 * period;
    let hole = min(clamp(0.5 - (sqrt(cx * cx + cy * cy) - r), 0.0, 1.0), paper * cell_area);
    return 1.0 - hole;
}
fn halftone_eval(rgb: vec3<f32>, x: i32, y: i32, base: u32) -> vec3<f32> {
    let p0 = fx[base];
    let p2 = fx[base + 2u];
    let c = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    if (p2.z != 0.0 && c.r >= p2.w && c.g >= p2.w && c.b >= p2.w) { return rgb; }
    if (p2.y != 0.0) {
        let tone = vec3<f32>(
            clamp((c.r - 0.5) * (1.0 + p0.z) + 0.5 + p0.w, 0.0, 1.0),
            clamp((c.g - 0.5) * (1.0 + p0.z) + 0.5 + p0.w, 0.0, 1.0),
            clamp((c.b - 0.5) * (1.0 + p0.z) + 0.5 + p0.w, 0.0, 1.0),
        );
        return cmyk_eval(tone, x, y, base + 5u);
    }
    let tone = 0.3 * c.r + 0.59 * c.g + 0.11 * c.b;
    let v = 1.0 - halftone_dot_s(tone, x, y, 2u, base);
    return vec3<f32>(v, v, v);
}
fn adjust_in(c: vec4<f32>) -> vec3<f32> {
    let a = floor(clamp(c.a, 0.0, 1.0) * 32768.0 + 0.5);
    if (a <= 0.0) { return vec3<f32>(0.0); }
    let q = min(floor(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * 32768.0 + vec3<f32>(0.5)), vec3<f32>(a));
    return q / a;
}
fn adjust_out(rgb: vec3<f32>, c_in: vec4<f32>) -> vec4<f32> {
    let a = floor(clamp(c_in.a, 0.0, 1.0) * 32768.0 + 0.5);
    if (a <= 0.0) { return c_in; }
    let q = floor(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * a + vec3<f32>(0.5));
    return vec4<f32>(q / 32768.0, a / 32768.0);
}
fn apply_cmyk_fx(c: vec4<f32>, gx: i32, gy: i32, base: u32) -> vec4<f32> {
    if (c.a <= 0.0) { return c; }
    let st = adjust_in(c);
    return adjust_out(cmyk_eval(st, gx, gy, base), c);
}
fn apply_halftone_fx(c: vec4<f32>, gx: i32, gy: i32, base: u32) -> vec4<f32> {
    if (c.a <= 0.0) { return c; }
    let st = adjust_in(c);
    return adjust_out(halftone_eval(st, gx, gy, base), c);
}
fn apply_lineart_fx(c: vec4<f32>, field_idx: u32, lx: u32, ly: u32) -> vec4<f32> {
    if (c.a <= 0.0) { return c; }
    let p0 = fx[p.la_param];
    let p1 = fx[p.la_param + 1u];
    let p2 = fx[p.la_param + 2u];
    let intensity = p0.x;
    if (intensity <= 1e-6) { return c; }
    let st = adjust_in(c);
    let t = clamp(0.2126 * st.r + 0.7152 * st.g + 0.0722 * st.b, 0.0, 1.0);
    let w0 = clamp((0.5 - t) * 2.0, 0.0, 1.0);
    let w1 = clamp(1.0 - abs(t - 0.5) * 2.0, 0.0, 1.0);
    let w2 = clamp((t - 0.5) * 2.0, 0.0, 1.0);
    let opacity = clamp(w0 * p0.z + w1 * p0.w + w2 * p1.x, 0.0, 1.0);
    if (opacity <= 1e-6) { return c; }
    let max_diff = fields[field_idx * 4096u + ly * 64u + lx];
    let edge_soft = p1.y;
    let edge_mask = smoothstep(0.06, 0.06 + edge_soft, max_diff);
    let alpha = clamp(edge_mask * clamp(max_diff * 1.2, 0.0, 1.0) * intensity * opacity, 0.0, 1.0);
    if (alpha <= 0.0) { return c; }
    let lc = vec3<f32>(p1.z, p1.w, p2.x);
    var blended = lc;
    let bi = u32(p2.y);
    if (bi == 1u) { blended = st * lc; }
    else if (bi == 2u) { blended = vec3<f32>(1.0 - (1.0 - st.r) * (1.0 - lc.r), 1.0 - (1.0 - st.g) * (1.0 - lc.g), 1.0 - (1.0 - st.b) * (1.0 - lc.b)); }
    else if (bi == 3u) {
        blended = vec3<f32>(
            select(2.0 * st.r * lc.r, 1.0 - 2.0 * (1.0 - st.r) * (1.0 - lc.r), st.r >= 0.5),
            select(2.0 * st.g * lc.g, 1.0 - 2.0 * (1.0 - st.g) * (1.0 - lc.g), st.g >= 0.5),
            select(2.0 * st.b * lc.b, 1.0 - 2.0 * (1.0 - st.b) * (1.0 - lc.b), st.b >= 0.5),
        );
    }
    let out = clamp(st + (blended - st) * alpha, vec3<f32>(0.0), vec3<f32>(1.0));
    return adjust_out(out, c);
}
fn shade(r: vec2<u32>, lx: u32, ly: u32) -> u32 {
    var c = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    if (p.isolate != 1u) { c = p.bg; }
    for (var i = r.x; i < r.x + r.y; i++) {
        let e = entries[i];
        if (e.slot == 4294967295u) { c = apply_bc(c); continue; }
        if (e.slot == 4294967294u) { c = apply_curves(c); continue; }
        if (e.slot == 4294967293u) {
            let gx = bitcast<i32>(e.kx) * 64 + i32(lx);
            let gy = bitcast<i32>(e.ky) * 64 + i32(ly);
            c = apply_cmyk_fx(c, gx, gy, e.pad);
            continue;
        }
        if (e.slot == 4294967292u) {
            let gx = bitcast<i32>(e.kx) * 64 + i32(lx);
            let gy = bitcast<i32>(e.ky) * 64 + i32(ly);
            c = apply_halftone_fx(c, gx, gy, e.pad);
            continue;
        }
        if (e.slot == 4294967291u) { c = apply_lineart_fx(c, e.pad, lx, ly); continue; }
        let at = vec2<u32>((e.slot % 64u) * 64u + lx, ((e.slot / 64u) % 64u) * 64u + ly);
        let v = textureLoad(atlas, at, e.slot / 4096u, 0);
        if (v.a == 0u) { continue; }
        c = composite(e.mode, c, vec4<f32>(v) * p.one, e.op);
    }
    if (p.isolate != 0u) { c = vec4<f32>(c.rgb + p.bg.rgb * (1.0 - c.a), 1.0); }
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

fn jf(i: u32) -> f32 { return bitcast<f32>(job[i]); }

@compute @workgroup_size(8, 8, 1)
fn build_padded(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    if (id.z >= nk || id.x >= 84u || id.y >= 84u) { return; }
    let nbase = 16u + id.z * 11u;
    let kx = i32(job[nbase]);
    let ky = i32(job[nbase + 1u]);
    let gx = kx * 64 + i32(id.x) - 10;
    let gy = ky * 64 + i32(id.y) - 10;
    var c = vec4<f32>(jf(12u), jf(13u), jf(14u), jf(15u));
    if (gx >= 0 && gy >= 0) {
        let tx = gx / 64;
        let ty = gy / 64;
        let nx = tx - (kx - 1);
        let ny = ty - (ky - 1);
        if (nx >= 0 && nx < 3 && ny >= 0 && ny < 3) {
            let slot = job[nbase + 2u + u32(ny * 3 + nx)];
            if (slot != 4294967295u) {
                let at = vec2<u32>((slot % 64u) * 64u + u32(gx - tx * 64), ((slot / 64u) % 64u) * 64u + u32(gy - ty * 64));
                let v = textureLoad(atlas, at, slot / 4096u, 0);
                c = composite(job[2], c, vec4<f32>(v) * (1.0 / 32768.0), bitcast<f32>(job[3]));
            }
        }
    }
    let nb = job[1];
    let obase = 16u + nk * 11u;
    for (var i = 0u; i < nb; i = i + 1u) {
        let kind = job[obase + i * 2u];
        let base = job[obase + i * 2u + 1u];
        if (kind == 1u) { c = apply_cmyk_fx(c, gx, gy, base); }
        else if (kind == 2u) { c = apply_halftone_fx(c, gx, gy, base); }
    }
    padded[id.z * 7056u + id.y * 84u + id.x] = c;
}

@compute @workgroup_size(8, 8, 1)
fn compute_field(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    if (id.z >= nk || id.x >= 64u || id.y >= 64u) { return; }
    let count = job[7];
    let weight = jf(8u);
    let gbase = job[5];
    let base = id.z * 7056u;
    let px = id.x + 10u;
    let py = id.y + 10u;
    let c = padded[base + py * 84u + px];
    var v = 0.0;
    if (c.a > 0.0) {
        let cl = 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        var acc = 0.0;
        for (var i = 0u; i < count; i = i + 1u) {
            let t = taps[i];
            let nx = i32(px) + i32(t.x);
            let ny = i32(py) + i32(t.y);
            if (nx >= 0 && ny >= 0 && nx < 84 && ny < 84) {
                let nc = padded[base + u32(ny) * 84u + u32(nx)];
                let nl = 0.2126 * nc.r + 0.7152 * nc.g + 0.0722 * nc.b;
                let luma_term = abs(nl - cl) * 2.4;
                if (luma_term >= 1.0) {
                    acc = acc + t.z;
                } else {
                    let d = nc.rgb - c.rgb;
                    let chroma_sq = dot(d, d);
                    if (chroma_sq * 2.1025 <= luma_term * luma_term * 0.9999) {
                        acc = acc + luma_term * t.z;
                    } else {
                        acc = acc + min(max(sqrt(chroma_sq) * 1.45, luma_term), 1.0) * t.z;
                    }
                }
            }
        }
        v = clamp(acc / weight, 0.0, 1.0);
    }
    field_out[(gbase + id.z) * 4096u + id.y * 64u + id.x] = v;
}
"#;

const PER_PAGE: u32 = 4096;
const DT: u32 = 256;
/// Сколько плиток LineArt считать за одну привязку `gpu_live_padded` (256·7056·16 ≈ 28 МиБ,
/// с запасом ниже лимита storage-binding 128 МиБ).
const LA_CHUNK: usize = 256;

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
    entries: Vec<[u32; 6]>,
    instances: Vec<[u32; 8]>,
    passes: Vec<PendingPass>,
}

pub(crate) struct GpuState {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    renderer: Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>>,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    compute_layout: wgpu::BindGroupLayout,
    build_pipeline: wgpu::ComputePipeline,
    field_pipeline: wgpu::ComputePipeline,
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
    param_buf: Option<wgpu::Buffer>,
    field_buf: Option<wgpu::Buffer>,
    padded_buf: Option<wgpu::Buffer>,
    job_buf: Option<wgpu::Buffer>,
    taps_buf: Option<wgpu::Buffer>,
    taps_key: Option<u32>,
    taps_count: u32,
    taps_weight: f32,
    fx_bytes: Vec<u8>,
    below_ops: Vec<(u32, u32)>,
    la_active: bool,
    la_thickness: f32,
    la_param_base: u32,
    la_layer_uid: u64,
    la_layer_mode: u32,
    la_layer_op: f32,
    la_keys: Vec<Key>,
    la_slots: Vec<[u32; 9]>,    last_build: std::time::Duration,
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


const TAG_CMYK: u32 = u32::MAX - 2;
const TAG_HALFTONE: u32 = u32::MAX - 3;
const TAG_LINEART: u32 = u32::MAX - 4;

fn sc_deg(deg: f32) -> (f32, f32) {
    (deg * 3.141_592_7f32 / 180.0).sin_cos()
}

fn push_cmyk_fx(out: &mut Vec<f32>, cell_size: f32, angle: f32, amts: [f32; 4]) {
    let cell = cell_size.clamp(2.0, 512.0);
    out.extend_from_slice(&[cell, cell * 0.86, 0.0, 0.0]);
    let (sc, cc) = sc_deg(angle + 15.0);
    let (sm, cm) = sc_deg(angle + 75.0);
    out.extend_from_slice(&[sc, cc, sm, cm]);
    let (sy, cy) = sc_deg(angle);
    let (sk, ck) = sc_deg(angle + 45.0);
    out.extend_from_slice(&[sy, cy, sk, ck]);
    out.extend_from_slice(&amts);
}

fn push_halftone_fx(out: &mut Vec<f32>, h: &Halftone) {
    let period = h.size.clamp(1.0, 512.0);
    out.extend_from_slice(&[
        period,
        h.jitter.clamp(0.0, 100.0) / 100.0,
        h.contrast.clamp(-100.0, 100.0) / 100.0,
        h.brightness.clamp(-100.0, 100.0) / 200.0,
    ]);
    let shape = HalftoneShape::ALL.iter().position(|s| *s == h.shape).unwrap_or(0) as f32;
    let merge = match h.shape {
        HalftoneShape::Round => 0.785_398_2,
        HalftoneShape::Diamond | HalftoneShape::Ellipse => 0.5,
        HalftoneShape::Square | HalftoneShape::Cross | HalftoneShape::Line => 1.0,
    };
    out.extend_from_slice(&[
        h.white.clamp(0.0, 100.0) / 100.0,
        h.black.clamp(0.0, 100.0) / 100.0,
        h.density.clamp(0.0, 100.0) / 50.0,
        merge,
    ]);
    out.extend_from_slice(&[shape, h.color as u32 as f32, h.preserve_white as u32 as f32, 252.0 / 255.0]);
    let (s15, c15) = (h.angle + 15.0).to_radians().sin_cos();
    let (s75, c75) = (h.angle + 75.0).to_radians().sin_cos();
    out.extend_from_slice(&[s15, c15, s75, c75]);
    let (s0, c0) = h.angle.to_radians().sin_cos();
    out.extend_from_slice(&[s0, c0, 0.0, 0.0]);
    let ink = ((h.density.clamp(0.0, 100.0) - 50.0) * 2.0 / 100.0).clamp(-1.0, 1.0);
    push_cmyk_fx(out, h.size, h.angle, [ink; 4]);
}

fn push_lineart_fx(out: &mut Vec<f32>, la: &LineArt) {
    let intensity: f32 = la.intensity.clamp(0.0, 300.0) / 100.0;
    let sharpness: f32 = la.sharpness.clamp(0.0, 100.0) / 100.0;
    let zone = [
        (la.shadows / 100.0).clamp(0.0, 1.0),
        (la.midtones / 100.0).clamp(0.0, 1.0),
        (la.highlights / 100.0).clamp(0.0, 1.0),
    ];
    let edge_soft: f32 = (0.085f32 - sharpness.powf(1.35) * 0.082).max(1e-5);
    let bi = match la.blend {
        LineArtBlend::Normal => 0.0,
        LineArtBlend::Multiply => 1.0,
        LineArtBlend::Screen => 2.0,
        LineArtBlend::Overlay => 3.0,
    };
    out.extend_from_slice(&[intensity, sharpness, zone[0], zone[1]]);
    out.extend_from_slice(&[zone[2], edge_soft, la.color[0] as f32 / 255.0, la.color[1] as f32 / 255.0]);
    out.extend_from_slice(&[la.color[2] as f32 / 255.0, bi, 0.0, 0.0]);
}

pub(crate) fn param_base_of(stack: &GpuStack<'_>, upto: usize) -> u32 {
    let mut n = 0u32;
    for op in &stack[..upto] {
        n += match op {
            GpuOp::Cmyk(_) => 4,
            GpuOp::Halftone(_) => 9,
            GpuOp::LineArt(_) => 3,
            _ => 0,
        };
    }
    n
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
                entry(5, storage(true)),
                entry(6, storage(true)),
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
        let centry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let compute_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_live_compute"),
            entries: &[
                centry(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Uint, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false }),
                centry(5, storage(true)),
                centry(7, storage(false)),
                centry(8, storage(false)),
                centry(9, storage(true)),
                centry(10, storage(true)),
            ],
        });
        let compute_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_live_compute"),
            bind_group_layouts: &[&compute_layout],
            push_constant_ranges: &[],
        });
        let build_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_build_padded"),
            layout: Some(&compute_pl),
            module: &module,
            entry_point: "build_padded",
            compilation_options: Default::default(),
            cache: None,
        });
        let field_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_field"),
            layout: Some(&compute_pl),
            module: &module,
            entry_point: "compute_field",
            compilation_options: Default::default(),
            cache: None,
        });        let lut_buf = device.create_buffer(&wgpu::BufferDescriptor {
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
            compute_layout,
            build_pipeline,
            field_pipeline,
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
            param_buf: None,
            field_buf: None,
            padded_buf: None,
            job_buf: None,
            taps_buf: None,
            taps_key: None,
            taps_count: 0,
            taps_weight: 1.0,
            fx_bytes: Vec::new(),
            below_ops: Vec::new(),
            la_active: false,
            la_thickness: 13.0,
            la_param_base: 0,
            la_layer_uid: 0,
            la_layer_mode: 0,
            la_layer_op: 1.0,
            la_keys: Vec::new(),
            la_slots: Vec::new(),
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
        let la_pos = stack.iter().position(|op| matches!(op, GpuOp::LineArt(_)));
        let mut fx: Vec<f32> = Vec::new();
        let mut below_ops: Vec<(u32, u32)> = Vec::new();
        let mut la_active = false;
        let mut la_thickness = 13.0f32;
        let mut la_param_base = 0u32;
        let mut la_layer_uid = 0u64;
        let mut la_layer_mode = 0u32;
        let mut la_layer_op = 1.0f32;
        if la_pos.is_some() {
            if let Some(GpuOp::Layer(l, mode, op)) = stack.first() {
                la_layer_uid = l.uid;
                la_layer_mode = *mode;
                la_layer_op = *op;
            }
        }
        for (i, op) in stack.iter().enumerate() {
            match op {
                GpuOp::Cmyk(c) => {
                    let base = (fx.len() / 4) as u32;
                    let amt = |v: f32| (v / 100.0).clamp(-1.0, 1.0);
                    push_cmyk_fx(&mut fx, c.dot_size, c.angle, [amt(c.cyan), amt(c.magenta), amt(c.yellow), amt(c.black)]);
                    if la_pos.is_some_and(|p| i < p) {
                        below_ops.push((1, base));
                    }
                }
                GpuOp::Halftone(h) => {
                    let base = (fx.len() / 4) as u32;
                    push_halftone_fx(&mut fx, h);
                    if la_pos.is_some_and(|p| i < p) {
                        below_ops.push((2, base));
                    }
                }
                GpuOp::LineArt(la) => {
                    la_active = true;
                    la_thickness = la.thickness;
                    la_param_base = (fx.len() / 4) as u32;
                    push_lineart_fx(&mut fx, la);
                }
                _ => {}
            }
        }
        self.fx_bytes = fx.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.below_ops = below_ops;
        self.la_active = la_active;
        self.la_thickness = la_thickness;
        self.la_param_base = la_param_base;
        self.la_layer_uid = la_layer_uid;
        self.la_layer_mode = la_layer_mode;
        self.la_layer_op = la_layer_op;
        let has_print = stack.iter().any(|op| matches!(op, GpuOp::Cmyk(_) | GpuOp::Halftone(_) | GpuOp::LineArt(_)));
        let iso_code = if has_print { 2u32 } else if isolate { 1u32 } else { 0u32 };
        let mut params = Vec::with_capacity(64);
        for v in bg {
            params.extend_from_slice(&v.to_le_bytes());
        }
        params.extend_from_slice(&(1.0 / paint_core::pixel::ONE as f32).to_le_bytes());
        params.extend_from_slice(&self.pages.to_le_bytes());
        params.extend_from_slice(&iso_code.to_le_bytes());
        params.extend_from_slice(&positive.to_le_bytes());
        params.extend_from_slice(&(la_active as u32).to_le_bytes());
        params.extend_from_slice(&la_param_base.to_le_bytes());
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
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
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

    pub(crate) fn submit(&mut self, entries: Vec<[u32; 6]>, instances: Vec<[u32; 8]>, passes: Vec<(Arc<GpuTileInner>, usize, usize)>) -> bool {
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
            self.la_keys.clear();
            self.la_slots.clear();
            return;
        };
        let copies = std::mem::take(&mut self.preview_copies);
        let la_keys = std::mem::take(&mut self.la_keys);
        let la_slots = std::mem::take(&mut self.la_slots);
        let Some(atlas) = &self.atlas else { return };
        if job.passes.is_empty() {
            return;
        }
        if !copies.is_empty() {
            let _ = crate::gpu_tip::copy_vram_views_to_atlas(&copies, &atlas.texture, encoder);
        }
        let cast6 = |v: &[[u32; 6]]| -> Vec<u8> { v.iter().flatten().flat_map(|x| x.to_le_bytes()).collect() };
        let cast8 = |v: &[[u32; 8]]| -> Vec<u8> { v.iter().flatten().flat_map(|x| x.to_le_bytes()).collect() };
        let entry_bytes = if job.entries.is_empty() { vec![0u8; 24] } else { cast6(&job.entries) };
        let inst_bytes = cast8(&job.instances);
        let eb = Self::ensure_buf(&self.device, &mut self.entry_buf, entry_bytes.len() as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_entries").clone();
        let ib = Self::ensure_buf(&self.device, &mut self.inst_buf, inst_bytes.len() as u64, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, "gpu_live_inst").clone();
        let ub = Self::ensure_buf(&self.device, &mut self.uniform_buf, 64, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, "gpu_live_params").clone();
        let fx_write = if self.fx_bytes.is_empty() { vec![0u8; 64] } else { self.fx_bytes.clone() };
        let pb = Self::ensure_buf(&self.device, &mut self.param_buf, fx_write.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_fx").clone();
        self.queue.write_buffer(&eb, 0, &entry_bytes);
        self.queue.write_buffer(&ib, 0, &inst_bytes);
        self.queue.write_buffer(&ub, 0, &self.params);
        self.queue.write_buffer(&pb, 0, &fx_write);
        let nk = if self.la_active { la_keys.len() } else { 0 };
        if self.la_active {
            let key_bits = self.la_thickness.to_bits();
            if self.taps_key != Some(key_bits) {
                let (taps, weight) = paint_core::adjust::line_art_taps(self.la_thickness);
                let mut bytes = Vec::with_capacity(taps.len() * 16);
                for t in &taps {
                    for v in t {
                        bytes.extend_from_slice(&v.to_le_bytes());
                    }
                }
                let tb = Self::ensure_buf(&self.device, &mut self.taps_buf, bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_taps").clone();
                self.queue.write_buffer(&tb, 0, &bytes);
                self.taps_count = taps.len() as u32;
                self.taps_weight = weight;
                self.taps_key = Some(key_bits);
            }
        }
        let fsz = if nk > 0 { (nk * 4096 * 4) as u64 } else { 64 };
        let fb = Self::ensure_buf(&self.device, &mut self.field_buf, fsz.max(64), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_fields").clone();
        if nk > 0 && la_slots.len() == nk {
            // Плиток LineArt может быть больше тысячи (например, разбрызгивание по всему
            // холсту в один кадр). Одна привязка `gpu_live_padded` (7056·16 байт на плитку при
            // лимите 128 МиБ) на 1200 плитках падает с ошибкой валидации, поэтому считаем
            // пачками: поле каждой пачки дописывается в свой срез общего `field_buf`.
            use wgpu::util::DeviceExt;
            let chunk = nk.min(LA_CHUNK);
            let psz = (chunk * 7056 * 16) as u64;
            let padded_buf = Self::ensure_buf(&self.device, &mut self.padded_buf, psz, wgpu::BufferUsages::STORAGE, "gpu_live_padded").clone();
            let tb = self.taps_buf.as_ref().expect("taps buffer");
            let make_words = |base: usize, cnk: usize| -> Vec<u32> {
                let mut words = vec![0u32; 16];
                words[0] = cnk as u32;
                words[1] = self.below_ops.len() as u32;
                words[2] = self.la_layer_mode;
                words[3] = self.la_layer_op.to_bits();
                words[4] = self.la_param_base;
                words[5] = base as u32;
                words[7] = self.taps_count;
                words[8] = self.taps_weight.to_bits();
                for i in 0..4 {
                    let mut b = [0u8; 4];
                    b.copy_from_slice(&self.params[i * 4..i * 4 + 4]);
                    words[12 + i] = f32::from_le_bytes(b).to_bits();
                }
                for i in base..base + cnk {
                    let k = la_keys[i];
                    words.push(k.0 as u32);
                    words.push(k.1 as u32);
                    for s in la_slots[i] {
                        words.push(s);
                    }
                }
                for (kind, base) in &self.below_ops {
                    words.push(*kind);
                    words.push(*base);
                }
                words
            };
            let bind_compute = |jb: &wgpu::Buffer, padded: &wgpu::Buffer| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("gpu_live_compute"),
                    layout: &self.compute_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&atlas.view) },
                        wgpu::BindGroupEntry { binding: 5, resource: pb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 7, resource: padded.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 8, resource: fb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 9, resource: jb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 10, resource: tb.as_entire_binding() },
                    ],
                })
            };
            let encode_compute = |encoder: &mut wgpu::CommandEncoder, cb: &wgpu::BindGroup, cnk: usize| {
                {
                    let mut cp = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_build"), timestamp_writes: None });
                    cp.set_pipeline(&self.build_pipeline);
                    cp.set_bind_group(0, cb, &[]);
                    cp.dispatch_workgroups(11, 11, cnk as u32);
                }
                {
                    let mut cp = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_field"), timestamp_writes: None });
                    cp.set_pipeline(&self.field_pipeline);
                    cp.set_bind_group(0, cb, &[]);
                    cp.dispatch_workgroups(8, 8, cnk as u32);
                }
            };
            if nk <= LA_CHUNK {
                let words = make_words(0, nk);
                let job_bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let jb = Self::ensure_buf(&self.device, &mut self.job_buf, job_bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_job").clone();
                self.queue.write_buffer(&jb, 0, &job_bytes);
                let cb = bind_compute(&jb, &padded_buf);
                encode_compute(encoder, &cb, nk);
            } else {
                // Каждая пачка — отдельный submit перед основным энкодером кадра: запись
                // буфера задания для следующей пачки идёт уже после предыдущего submit.
                let mut base = 0usize;
                while base < nk {
                    let cnk = (nk - base).min(LA_CHUNK);
                    let words = make_words(base, cnk);
                    let job_bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let jb = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("gpu_live_job_chunk"),
                        contents: &job_bytes,
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                    let cb = bind_compute(&jb, &padded_buf);
                    let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_lineart_chunk") });
                    encode_compute(&mut enc, &cb, cnk);
                    self.queue.submit(Some(enc.finish()));
                    base += cnk;
                }
            }
        }
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_live"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&atlas.view) },
                wgpu::BindGroupEntry { binding: 1, resource: eb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: ub.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: self.lut_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: self.curve_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: pb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: fb.as_entire_binding() },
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

    pub(crate) fn set_lineart_keys(&mut self, keys: Vec<Key>, slots: Vec<[u32; 9]>) {
        self.la_keys = keys;
        self.la_slots = slots;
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

pub(crate) fn submit(st: &mut GpuState, entries: Vec<[u32; 6]>, instances: Vec<[u32; 8]>, passes: Vec<(Arc<GpuTileInner>, usize, usize)>) {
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

pub(crate) fn op_entry(op: &GpuOp<'_>, slot: Option<u32>, key: Key, base: u32) -> Option<[u32; 6]> {
    let kx = key.0 as u32;
    let ky = key.1 as u32;
    match op {
        GpuOp::Layer(_, mode, oper) => slot.map(|slot| [slot, *mode, oper.to_bits(), 0, kx, ky]),
        GpuOp::Brightness { .. } => Some([u32::MAX, 0, 1.0f32.to_bits(), 0, kx, ky]),
        GpuOp::Curves { .. } => Some([u32::MAX - 1, 0, 1.0f32.to_bits(), 0, kx, ky]),
        GpuOp::Cmyk(_) => Some([TAG_CMYK, 0, 1.0f32.to_bits(), base, kx, ky]),
        GpuOp::Halftone(_) => Some([TAG_HALFTONE, 0, 1.0f32.to_bits(), base, kx, ky]),
        GpuOp::LineArt(_) => Some([TAG_LINEART, 0, 1.0f32.to_bits(), base, kx, ky]),
    }
}

pub(crate) fn set_lineart_keys(st: &mut GpuState, keys: Vec<Key>, slots: Vec<[u32; 9]>) {
    st.set_lineart_keys(keys, slots);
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
#[cfg(test)]
mod tests {
    use super::*;
    use paint_core::adjust::{Adjust, CmykScreen, Halftone, LineArt, LineArtBlend, HalftoneShape};
    use paint_core::layer::Layer;
    use paint_core::pixel::from_f32;

    fn device() -> Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>)> {
        let backends = wgpu::util::backend_bits_from_env().unwrap_or(wgpu::Backends::PRIMARY);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends, ..Default::default() });
        let adapter = instance.enumerate_adapters(backends).into_iter().next()?;
        let desc = wgpu::DeviceDescriptor { label: Some("gpu_live_test"), required_limits: adapter.limits(), ..Default::default() };
        let (d, q) = pollster::block_on(adapter.request_device(&desc, None)).ok()?;
        Some((Arc::new(d), Arc::new(q)))
    }

    fn build_doc(cmyk: Option<CmykScreen>, half: Option<Halftone>, line: Option<LineArt>) -> Document {
        let mut doc = Document::new(128, 128);
        doc.layers.clear();
        let mut base = Layer::new("paint");
        let mut px = vec![[0u16; 4]; 128 * 128];
        for y in 0..128 {
            for x in 0..128 {
                let inside = x >= 18 && x < 112 && y >= 22 && y < 106;
                let c = if inside {
                    let t = x as f32 / 127.0;
                    let s = (y as f32 / 127.0 * 6.0).sin() * 0.5 + 0.5;
                    [0.15 + 0.7 * t, 0.2 + 0.6 * s, 0.8 - 0.55 * t, 1.0]
                } else {
                    [1.0, 1.0, 1.0, 1.0]
                };
                px[y * 128 + x] = if inside { from_f32(c) } else { [0, 0, 0, 0] };
            }
        }
        base.pixels.write_rect(0, 0, 128, 128, &px);
        doc.layers.push(base);
        if let Some(c) = cmyk {
            let mut l = Layer::new("cmyk");
            l.adjust = Some(Adjust::CmykScreenPrint(c));
            doc.layers.push(l);
        }
        if let Some(h) = half {
            let mut l = Layer::new("halftone");
            l.adjust = Some(Adjust::Halftone(h));
            doc.layers.push(l);
        }
        if let Some(la) = line {
            let mut l = Layer::new("line");
            l.adjust = Some(Adjust::LineArt(la));
            doc.layers.push(l);
        }
        doc
    }

    /// Сравнить показ стопки, посчитанный вычислителем на GPU, с эталоном CPU по всей
    /// площади четырёх плиток (128×128), включая полупрозрачные края.
    fn check_display(d: &Arc<wgpu::Device>, q: &Arc<wgpu::Queue>, doc: &Document, label: &str) {
        let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        assert!(st.ensure_atlas(4, 1));
        st.step();
        st.set_params(bg, &stack, isolate);
        let layer_uid = match &stack[0] {
            GpuOp::Layer(l, _, _) => l.uid,
            _ => panic!("layer first"),
        };
        let keys = [(0, 0), (1, 0), (0, 1), (1, 1)];
        for k in keys {
            st.ensure_tile(layer_uid, k, doc.layer(&[0]).and_then(|l| l.pixels.tiles.get(&k)));
        }
        let mut entries: Vec<[u32; 6]> = Vec::new();
        let mut instances: Vec<[u32; 8]> = Vec::new();
        let mut passes = Vec::new();
        let mut targets = Vec::new();
        let mut la_keys = Vec::new();
        let mut la_slots = Vec::new();
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        for k in keys {
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            let inner = tex.inner();
            let start = entries.len();
            for (si, op) in stack.iter().enumerate() {
                match op {
                    GpuOp::Layer(l, m, o) => {
                        let slot = st.ensure_tile(l.uid, k, doc.layer(&[0]).and_then(|lay| lay.pixels.tiles.get(&k)));
                        if let Some(slot) = slot {
                            entries.push([slot, *m, o.to_bits(), 0, k.0 as u32, k.1 as u32]);
                        }
                    }
                    GpuOp::LineArt(_) => {
                        let mut slots = [u32::MAX; 9];
                        for dy in -1..=1i32 {
                            for dx in -1..=1i32 {
                                let nk = (k.0 + dx, k.1 + dy);
                                let slot = st.slots.get(&(layer_uid, nk)).map(|s| s.slot);
                                if let Some(s) = slot { slots[((dy + 1) * 3 + (dx + 1)) as usize] = s; }
                            }
                        }
                        let idx = la_keys.len() as u32;
                        la_keys.push(k);
                        la_slots.push(slots);
                        entries.push([TAG_LINEART, 0, 1.0f32.to_bits(), idx, k.0 as u32, k.1 as u32]);
                    }
                    _ => {
                        if let Some(e) = op_entry(op, None, k, param_base_of(&stack, si)) {
                            entries.push(e);
                        }
                    }
                }
            }
            let count = entries.len() - start;
            instances.push(instance(start, count, 0, 0, 0));
            passes.push((inner, instances.len() - 1, 1));
            targets.push(tex);
        }
        st.set_lineart_keys(la_keys, la_slots);
        st.set_preview_copies(Vec::new());
        assert!(st.submit(entries, instances, passes));
        let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_test") });
        st.prepare(&mut enc);
        let sub = q.submit([enc.finish()]);
        d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
        let dr = doc.display_render();
        let mut worst = 0i32;
        let mut bad = 0usize;
        let mut sum = 0f64;
        let mut n = 0usize;
        let mut first = None;
        for (i, k) in keys.iter().enumerate() {
            let want = doc.render_tile_with(*k, &dr);
            let buf = d.create_buffer(&wgpu::BufferDescriptor { label: Some("read"), size: 256 * 256 * 4, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.copy_texture_to_buffer(
                wgpu::ImageCopyTexture { texture: &targets[i].inner.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(256) } },
                wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            );
            let sub = q.submit([enc.finish()]);
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            rx.recv().unwrap().unwrap();
            let data = slice.get_mapped_range();
            for y in 0..64usize {
                for x in 0..64usize {
                    let gp = &data[(y * 256 + x) * 4..];
                    let cp = &want[(y * 64 + x) * 4..];
                    for c in 0..3 {
                        let diff = (gp[c] as i32 - cp[c] as i32).abs();
                        if diff > worst { worst = diff; }
                        if diff > 8 { bad += 1; }
                        if diff > 16 && first.is_none() {
                            first = Some((*k, x, y, c, gp[c], cp[c]));
                        }
                        sum += diff as f64;
                        n += 1;
                    }
                }
            }
            drop(data);
            buf.unmap();
        }
        let (k, x, y, c, gv, cv) = first.unwrap_or(((0, 0), 0, 0, 0, 0, 0));
        eprintln!("gpu_live [{label}]: worst={worst} mean={:.3} bad(>8)={bad} of {n} first={:?}", sum / n as f64, (k, x, y, c, gv, cv));
        assert!(worst <= 16 && (bad as f64) < (n as f64) * 0.002, "[{label}] GPU display differs from CPU: worst={worst} bad={bad}/{n} at {:?}", (k, x, y, c, gv, cv));
    }

    fn la(t: f32, blend: LineArtBlend, color: [u8; 3]) -> LineArt {
        LineArt { thickness: t, blend, color, ..Default::default() }
    }

    #[test]
    fn print_adjust_stack_matches_cpu_display() {
        let Some((d, q)) = device() else { return };
        // Базовый стек: обычный слой + CMYK + «сетка» + «линии» (тот, что в адъюст-баре по умолчанию).
        check_display(&d, &q, &build_doc(Some(CmykScreen::default()), Some(Halftone::default()), Some(la(9.0, LineArtBlend::Multiply, [0, 0, 0]))), "default3");
        // CMYK и цветная «сетка» с неровностью, другой угол и размер точки.
        check_display(
            &d, &q,
            &build_doc(
                Some(CmykScreen { dot_size: 12.3, angle: 33.0, cyan: 40.0, magenta: -20.0, yellow: 30.0, black: 15.0 }),
                Some(Halftone { color: true, shape: HalftoneShape::Cross, jitter: 15.0, size: 7.2, angle: 18.0, density: 62.0, ..Default::default() }),
                Some(la(5.0, LineArtBlend::Overlay, [10, 20, 200])),
            ),
            "custom_cmyk_color_half_la5_overlay",
        );
        // Все формы моно-«сетки» с разными параметрами.
        for (shape, name) in [
            (HalftoneShape::Round, "round"), (HalftoneShape::Diamond, "diamond"), (HalftoneShape::Ellipse, "ellipse"),
            (HalftoneShape::Square, "square"), (HalftoneShape::Cross, "cross"), (HalftoneShape::Line, "line"),
        ] {
            let h = Halftone {
                size: 9.7, angle: -12.0, density: 73.0, contrast: 22.0, brightness: -15.0, jitter: 35.0,
                shape, color: false, preserve_white: false, white: 10.0, black: 5.0,
            };
            check_display(&d, &q, &build_doc(None, Some(h), Some(la(9.0, LineArtBlend::Screen, [200, 50, 10]))), name);
        }
        // «Линии» разных толщин и режимов наложения, без печатных коррекций под ними.
        for (t, blend, name) in [
            (3.0, LineArtBlend::Normal, "la3_normal"), (9.0, LineArtBlend::Multiply, "la9_multiply"),
            (14.0, LineArtBlend::Screen, "la14_screen"), (21.0, LineArtBlend::Overlay, "la21_overlay"),
        ] {
            check_display(&d, &q, &build_doc(None, None, Some(la(t, blend, [5, 40, 120]))), name);
        }
        // Настройки «Линий»: сила, резкость, тоновые зоны.
        let la_tuned = LineArt { intensity: 180.0, sharpness: 35.0, shadows: 60.0, midtones: 15.0, highlights: 30.0, ..la(11.0, LineArtBlend::Multiply, [0, 0, 0]) };
        check_display(&d, &q, &build_doc(Some(CmykScreen::default()), None, Some(la_tuned)), "la_tuned");
    }
}
