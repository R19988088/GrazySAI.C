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
use paint_core::adjust::{Adjust, CmykScreen, Details, Halftone, HalftoneShape, LineArt, LineArtBlend};
use paint_core::document::{GpuAdj, GpuOp, GpuStack};
use paint_core::tile::{Key, TILE};
use paint_core::Document;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

const SHADER: &str = r#"
struct E { slot: u32, mode: u32, op: f32, pad: u32, kx: u32, ky: u32, mask: u32, aux: u32 };
struct P { bg: vec4<f32>, chk0: vec4<f32>, chk1: vec4<f32>, coeff: vec4<f32>, one: f32, pages: u32, isolate: u32, positive: u32, la_has: u32, la_param: u32, pad1: u32, flags: u32 };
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
@group(0) @binding(11) var<storage, read_write> dluma: array<f32>;
@group(0) @binding(12) var<storage, read> paper_meta: array<f32>;
@group(0) @binding(13) var<storage, read> paper_lut: array<f32>;
@group(0) @binding(15) var<storage, read_write> chain_b: array<vec4<f32>>;
@group(0) @binding(17) var<storage, read> chain_slots: array<u32>;
@group(0) @binding(18) var<storage, read_write> chain_out_arr: array<u32>;
@group(0) @binding(20) var<storage, read> chain_src: array<u32>;
struct ChainStage { op: u32, pad0: u32, pad1: u32, pad2: u32 };
@group(0) @binding(19) var<uniform> chain_stage: ChainStage;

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
const LUT_STRIDE: u32 = 32769u;
const CURVE_STRIDE: u32 = 98307u;
fn apply_bc(cin: vec4<f32>, slot: u32, coeff_base: u32) -> vec4<f32> {
    if (cin.a <= 0.0) { return cin; }
    let lb = slot * LUT_STRIDE;
    if (cin.a == 1.0) {
        let rgb = clamp(cin.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        let q = vec3<u32>(floor(rgb * 32768.0 + vec3<f32>(0.5)));
        return vec4<f32>(
            f32(lut[lb + min(q.r, 32768u)]) * p.one,
            f32(lut[lb + min(q.g, 32768u)]) * p.one,
            f32(lut[lb + min(q.b, 32768u)]) * p.one,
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
    let co = fx[coeff_base];
    let pos = fx[coeff_base + 1u].x;
    var t = co.x * q + vec3<f32>(co.y * qa);
    if (pos > 0.5) { t = min(t, vec3<f32>(qa)); } else { t = max(t, vec3<f32>(0.0)); }
    let u = clamp(t * co.z + vec3<f32>(qa * co.w), vec3<f32>(0.0), vec3<f32>(qa));
    let v = (floor(u + vec3<f32>(0.5)) * p.one / cin.a) * cin.a;
    return vec4<f32>(v, cin.a);
}
fn apply_curves(cin: vec4<f32>, slot: u32) -> vec4<f32> {
    if (cin.a <= 0.0) { return cin; }
    let cb = slot * CURVE_STRIDE;
    let qa = u32(floor(clamp(cin.a, 0.0, 1.0) * 32768.0 + 0.5));
    if (qa == 0u) { return cin; }
    let qr = min(u32(floor(clamp(cin.r, 0.0, 1.0) * 32768.0 + 0.5)), qa);
    let qg = min(u32(floor(clamp(cin.g, 0.0, 1.0) * 32768.0 + 0.5)), qa);
    let qb = min(u32(floor(clamp(cin.b, 0.0, 1.0) * 32768.0 + 0.5)), qa);
    var o = vec3<u32>(0u);
    if (qa == 32768u) {
        o = vec3<u32>(curve_lut[cb + qr], curve_lut[cb + 32769u + qg], curve_lut[cb + 65538u + qb]);
    } else {
        let kr = min((qr * 32768u + qa / 2u) / qa, 32768u);
        let kg = min((qg * 32768u + qa / 2u) / qa, 32768u);
        let kb = min((qb * 32768u + qa / 2u) / qa, 32768u);
        o = vec3<u32>(
            (curve_lut[cb + kr] * qa + 16384u) >> 15u,
            (curve_lut[cb + 32769u + kg] * qa + 16384u) >> 15u,
            (curve_lut[cb + 65538u + kb] * qa + 16384u) >> 15u,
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
fn hue_from_sector(h: f32, chroma: f32, mx: f32) -> vec3<f32> {
    let sf = floor(h);
    let s = i32(sf);
    let f = (h - sf) * chroma;
    var r = mx;
    var g = mx;
    var b = mx;
    if (s <= 0) { r = mx; g = mx - chroma + f; b = mx - chroma; }
    else if (s == 1) { r = mx - f; g = mx; b = mx - chroma; }
    else if (s == 2) { r = mx - chroma; g = mx; b = mx - chroma + f; }
    else if (s == 3) { r = mx - chroma; g = mx - f; b = mx; }
    else if (s == 4) { r = mx - chroma + f; g = mx - chroma; b = mx; }
    else { r = mx; g = mx - chroma; b = mx - f; }
    return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
}
fn point_eval(st: vec3<f32>, base: u32) -> vec3<f32> {
    let hdr = fx[base];
    let kind = u32(hdr.x);
    var c = clamp(st, vec3<f32>(0.0), vec3<f32>(1.0));
    if (kind == 1u) {
        let q = fx[base + 1u];
        let denom = max(hdr.z - hdr.y, 1e-6);
        let t = clamp((c - vec3<f32>(hdr.y)) / vec3<f32>(denom), vec3<f32>(0.0), vec3<f32>(1.0));
        let gexp = 1.0 / max(hdr.w, 0.1);
        let p = pow(t, vec3<f32>(gexp));
        c = vec3<f32>(q.x, q.x, q.x) + p * vec3<f32>(q.y - q.x, q.y - q.x, q.y - q.x);
    } else if (kind == 2u) {
        let colorize = fx[base + 1u].x;
        let shift = hdr.y;
        let s = hdr.z;
        let l = hdr.w;
        let r = c.r;
        let g = c.g;
        let b = c.b;
        let mx = max(r, max(g, b));
        let mn = min(r, min(g, b));
        var chroma = mx - mn;
        var sum = mx + mn;
        var hh = 0.0;
        if (chroma > 0.0) {
            if (r >= g && r >= b) { hh = (g - b) / chroma; }
            else if (g >= b) { hh = (b - r) / chroma + 2.0; }
            else { hh = (r - g) / chroma + 4.0; }
        }
        hh += shift;
        if (hh < 0.0) { hh += 6.0; }
        if (hh >= 6.0) { hh -= 6.0; }
        if (colorize > 0.5) {
            let sat = (s + 1.0) * 0.5;
            var mid = sum * 0.5;
            if (l >= 0.0) { mid += (1.0 - mid) * l; } else { mid += mid * l; }
            var hi = 0.0;
            var lo = 0.0;
            if (mid >= 0.5) { hi = (1.0 - sat) * mid + sat; lo = mid * 2.0 - hi; }
            else { lo = (1.0 - sat) * mid; hi = mid * 2.0 - lo; }
            let sat2 = hi - lo;
            let ch = shift - floor(shift / 6.0) * 6.0;
            return hue_from_sector(ch, sat2, hi);
        }
        if (l >= 0.0) { sum += (2.0 - sum) * l; chroma -= chroma * l; }
        else { sum += sum * l; chroma += chroma * l; }
        if (s >= 0.0) {
            var lim = sum;
            if (sum >= 1.0) { lim = 2.0 - sum; }
            let w0 = (1.0 - chroma) * (1.0 - chroma);
            let w = w0 * w0;
            var t = (w * 1.2 + 1.0) * s * (1.0 - w);
            if (t > 1.0) { t = 1.0; }
            let sg = max(s - 0.8, 0.0) * 5.0;
            let g3 = sg * sg * sg;
            let kk = min(chroma * 128.0, 1.0);
            chroma += ((t - s) * (1.0 - g3) + s) * kk * (lim - chroma);
        } else {
            chroma += chroma * s;
        }
        let mx2 = (chroma + sum) * 0.5;
        c = hue_from_sector(hh, chroma, mx2);
    } else if (kind == 3u) {
        let count = u32(max(hdr.y, 0.0));
        let luma = clamp(c.r * 0.299 + c.g * 0.587 + c.b * 0.114, 0.0, 1.0);
        if (count == 0u) {
            c = vec3<f32>(luma);
        } else if (count == 1u) {
            c = fx[base + 1u].yzw;
        } else {
            var idx = count;
            for (var i = 0u; i < count; i++) {
                if (fx[base + 1u + i].x >= luma) { idx = i; break; }
            }
            if (idx == 0u) {
                c = fx[base + 1u].yzw;
            } else if (idx >= count) {
                c = fx[base + count].yzw;
            } else {
                let a = fx[base + idx];
                let b = fx[base + 1u + idx];
                let u = select(1.0, (luma - a.x) / (b.x - a.x), b.x > a.x);
                c = mix(a.yzw, b.yzw, clamp(u, 0.0, 1.0));
            }
        }
    } else if (kind == 4u) {
        c = vec3<f32>(1.0) - c;
    } else if (kind == 5u) {
        let n = max(hdr.y, 1.0);
        c = floor(c * n + vec3<f32>(0.5)) / n;
    } else if (kind == 6u) {
        let luma = c.r * 0.299 + c.g * 0.587 + c.b * 0.114;
        let v = select(0.0, 1.0, luma * 255.0 >= hdr.y);
        c = vec3<f32>(v);
    } else if (kind == 7u) {
        let b = hdr.y;
        let k = hdr.z;
        let d = hdr.w;
        let bb = b * b;
        if (b >= 0.0) { c = min(c + c * bb + vec3<f32>(bb), vec3<f32>(1.0)); }
        else { c = max(c - (vec3<f32>(1.0) - c) * bb - vec3<f32>(bb), vec3<f32>(0.0)); }
        if (d >= 0.0) {
            let m = max(c.r, max(c.g, c.b));
            if (m > 0.0) {
                let w = d * d * 4.0;
                c += (c * c / vec3<f32>(m) - c) * w;
            }
        } else {
            let luma = c.r * 0.299 + c.g * 0.587 + c.b * 0.114;
            c += (vec3<f32>(luma) - c) * (-d);
        }
        var kk = k + 1.0;
        if (k >= 0.0) { kk = k * k * 4.0 + 1.0; }
        c = (c - vec3<f32>(0.5)) * kk + vec3<f32>(0.5);
    } else if (kind == 8u) {
        let pres = hdr.y;
        let luma = c.r * 0.299 + c.g * 0.587 + c.b * 0.114;
        let s = clamp(1.0 - luma * 2.0, 0.0, 1.0);
        let h = clamp(luma * 2.0 - 1.0, 0.0, 1.0);
        let m = max(1.0 - s - h, 0.0);
        let zs = fx[base + 1u].xyz;
        let zm = fx[base + 2u].xyz;
        let zh = fx[base + 3u].xyz;
        c = clamp(c + (zs * s + zm * m + zh * h) * 0.005, vec3<f32>(0.0), vec3<f32>(1.0));
        if (pres > 0.5) {
            let nb = max(c.r * 0.299 + c.g * 0.587 + c.b * 0.114, 1e-6);
            let k = luma / nb;
            c = clamp(c * k, vec3<f32>(0.0), vec3<f32>(1.0));
        }
    }
    return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
}
fn apply_point_fx(cin: vec4<f32>, mode: u32, op: f32, base: u32) -> vec4<f32> {
    if (cin.a <= 0.0) { return cin; }
    let st = adjust_in(cin);
    let adj = point_eval(st, base);
    let k = op;
    if (k <= 0.0) { return cin; }
    let mixed = composite(mode, vec4<f32>(st, 1.0), vec4<f32>(adj, 1.0), k);
    return vec4<f32>(mixed.rgb * cin.a, cin.a);
}
// Внешнее смешивание коррекции с исходным пикселем: как в CPU `adjust_into`, в straight RGB
// с k = непрозрачность * маска; при Normal/100%/без маски возвращает уже готовый premult-результат.
fn finish_adjust(orig: vec4<f32>, adj: vec4<f32>, mode: u32, op: f32, mask_k: f32) -> vec4<f32> {
    if (orig.a <= 0.0) { return orig; }
    let k = clamp(op * mask_k, 0.0, 1.0);
    if (k <= 0.0) { return orig; }
    if (mode == 0u && k >= 1.0) { return adj; }
    let al = orig.a;
    let mixed = composite(mode, vec4<f32>(orig.rgb / al, 1.0), vec4<f32>(adj.rgb / al, 1.0), k);
    return vec4<f32>(mixed.rgb * al, al);
}
fn entry_mask_k(e: E, lx: u32, ly: u32) -> f32 {
    if (e.mask == 4294967295u) { return 1.0; }
    let at = vec2<u32>((e.mask % 64u) * 64u + lx, ((e.mask / 64u) % 64u) * 64u + ly);
    let m = textureLoad(atlas, at, e.mask / 4096u, 0).r;
    return 1.0 - min(f32(m), 16384.0) / 16384.0;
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
fn apply_lineart_field(c: vec4<f32>, max_diff: f32, base: u32) -> vec4<f32> {
    if (c.a <= 0.0) { return c; }
    let p0 = fx[base];
    let p1 = fx[base + 1u];
    let p2 = fx[base + 2u];
    let intensity = p0.x;
    if (intensity <= 1e-6) { return c; }
    let st = adjust_in(c);
    let t = clamp(0.2126 * st.r + 0.7152 * st.g + 0.0722 * st.b, 0.0, 1.0);
    let w0 = clamp((0.5 - t) * 2.0, 0.0, 1.0);
    let w1 = clamp(1.0 - abs(t - 0.5) * 2.0, 0.0, 1.0);
    let w2 = clamp((t - 0.5) * 2.0, 0.0, 1.0);
    let opacity = clamp(w0 * p0.z + w1 * p0.w + w2 * p1.x, 0.0, 1.0);
    if (opacity <= 1e-6) { return c; }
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
fn apply_lineart_fx(c: vec4<f32>, field_idx: u32, lx: u32, ly: u32) -> vec4<f32> {
    if (c.a <= 0.0) { return c; }
    let max_diff = fields[field_idx * 4096u + ly * 64u + lx];
    return apply_lineart_field(c, max_diff, p.la_param);
}
fn apply_details_fx(c: vec4<f32>, field_idx: u32, pb: u32, gx: i32, gy: i32, lx: u32, ly: u32) -> vec4<f32> {
    let alpha = c.a;
    if (alpha <= 1e-6) { return c; }
    let inv = 1.0 / alpha;
    let base = c.rgb * inv;
    let base_luma = base.r * 0.2126 + base.g * 0.7152 + base.b * 0.0722;
    let p0 = fx[pb];
    let p1 = fx[pb + 1u];
    let q2 = fx[pb + 2u];
    let sharpness = p0.x;
    let clarity = p0.y;
    let dehaze = p0.z;
    let structure = p0.w;
    let center_amount = p1.x;
    let emboss_amount = q2.w;
    let fidx = field_idx * 4u;
    let micro = fields[fidx * 4096u + ly * 64u + lx];
    let clarity_blur = fields[(fidx + 1u) * 4096u + ly * 64u + lx];
    let structure_blur = fields[(fidx + 2u) * 4096u + ly * 64u + lx];
    let emboss_field = fields[(fidx + 3u) * 4096u + ly * 64u + lx];
    var sharp_delta = 0.0;
    if (abs(sharpness) > 1e-6) {
        let d = base_luma - micro;
        let ad = abs(d);
        let tau = 0.004;
        var cor = d * ad / (2.0 * tau);
        if (ad > tau) {
            cor = select(-(ad - 0.5 * tau), ad - 0.5 * tau, d >= 0.0);
        }
        sharp_delta = clamp(sharpness * 0.55 * cor, -0.15, 0.15);
    }
    var clarity_detail = 0.0;
    if (abs(clarity) > 1e-6 || abs(dehaze) > 1e-6 || abs(center_amount) > 1e-6) {
        clarity_detail = base_luma - clarity_blur;
    }
    var structure_detail = 0.0;
    if (abs(structure) > 1e-6 || abs(dehaze) > 1e-6) {
        structure_detail = base_luma - structure_blur;
    }
    var center_detail = 0.0;
    if (abs(center_amount) > 1e-6) {
        let hc = p1.y * 0.5;
        let vc = p1.z * 0.5;
        let inv_max = 1.0 / max(sqrt(hc * hc + vc * vc), 1.0);
        let dx = f32(gx) + 0.5 - hc;
        let dy = f32(gy) + 0.5 - vc;
        let center_dist = sqrt(dx * dx + dy * dy) * inv_max;
        let t = clamp((center_dist - 0.18) * (1.0 / 0.82), 0.0, 1.0);
        let center_mask = 1.0 - t * t * (3.0 - 2.0 * t);
        center_detail = clarity_detail * (center_amount * 0.9) * (2.0 * center_mask - 1.0);
    }
    let dehaze_lift = dehaze * 0.22 * (0.6 - base_luma);
    var emboss_lift = 0.0;
    if (abs(emboss_amount) > 1e-6) {
        emboss_lift = clamp(emboss_amount * 0.55 * emboss_field, -0.15, 0.15);
    }
    let luma_delta = clarity_detail * (clarity * 0.7 + dehaze * 0.18)
        + structure_detail * (structure * 0.95 + dehaze * 0.24);
    let tgt = clamp(base_luma + sharp_delta + luma_delta + center_detail + dehaze_lift + emboss_lift, 0.0, 1.0);
    var rgb = vec3<f32>(0.0);
    if (base_luma <= 1e-4) {
        let d = tgt - base_luma;
        rgb = clamp(base + vec3<f32>(d), vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        let max_c = max(max(base.r, base.g), base.b);
        var k_max = 1e6;
        if (max_c > 1e-6) { k_max = 1.0 / max_c; }
        let k = clamp(tgt / base_luma, 0.0, k_max);
        rgb = base * k;
    }
    return vec4<f32>(rgb * alpha, alpha);
}
fn shade(r: vec2<u32>, lx: u32, ly: u32) -> u32 {
    var c = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    if (p.isolate != 1u) { c = p.bg; }
    if ((p.flags & 2u) != 0u) {
        let e0 = entries[r.x];
        let gx = bitcast<i32>(e0.kx) * 64 + i32(lx);
        let gy = bitcast<i32>(e0.ky) * 64 + i32(ly);
        let odd = (((gx >> 4) + (gy >> 4)) & 1) != 0;
        c = select(p.chk0, p.chk1, odd);
    }
    for (var i = r.x; i < r.x + r.y; i++) {
        let e = entries[i];
        if (e.slot == 4294967289u) { continue; }
        let mk = entry_mask_k(e, lx, ly);
        if (e.slot == 4294967288u) { c = apply_point_fx(c, e.mode, e.op * mk, e.pad); continue; }
        if (e.slot == 4294967295u) {
            let adj = apply_bc(c, e.pad, e.aux);
            c = finish_adjust(c, adj, e.mode, e.op, mk);
            continue;
        }
        if (e.slot == 4294967294u) {
            let adj = apply_curves(c, e.pad);
            c = finish_adjust(c, adj, e.mode, e.op, mk);
            continue;
        }
        if (e.slot == 4294967293u) {
            let gx = bitcast<i32>(e.kx) * 64 + i32(lx);
            let gy = bitcast<i32>(e.ky) * 64 + i32(ly);
            let adj = apply_cmyk_fx(c, gx, gy, e.pad);
            c = finish_adjust(c, adj, e.mode, e.op, mk);
            continue;
        }
        if (e.slot == 4294967292u) {
            let gx = bitcast<i32>(e.kx) * 64 + i32(lx);
            let gy = bitcast<i32>(e.ky) * 64 + i32(ly);
            let adj = apply_halftone_fx(c, gx, gy, e.pad);
            c = finish_adjust(c, adj, e.mode, e.op, mk);
            continue;
        }
        if (e.slot == 4294967291u) {
            let adj = apply_lineart_fx(c, e.pad, lx, ly);
            c = finish_adjust(c, adj, e.mode, e.op, mk);
            continue;
        }
        if (e.slot == 4294967290u) {
            let gx = bitcast<i32>(e.kx) * 64 + i32(lx);
            let gy = bitcast<i32>(e.ky) * 64 + i32(ly);
            let adj = apply_details_fx(c, e.pad, e.aux, gx, gy, lx, ly);
            c = finish_adjust(c, adj, e.mode, e.op, mk);
            continue;
        }
        let at = vec2<u32>((e.slot % 64u) * 64u + lx, ((e.slot / 64u) % 64u) * 64u + ly);
        let v = textureLoad(atlas, at, e.slot / 4096u, 0);
        if (v.a == 0u) { continue; }
        if (mk <= 0.0) { continue; }
        c = composite(e.mode, c, vec4<f32>(v) * p.one * mk, e.op);
    }
    if (p.isolate != 0u && p.bg.a > 0.0) { c = vec4<f32>(c.rgb + p.bg.rgb * (1.0 - c.a), 1.0); }
    let a = floor(clamp(c.a, 0.0, 1.0) * 32768.0 + 0.5);
    var px = 0u;
    if (a > 0.0) {
        let q = min(floor(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * 32768.0 + vec3<f32>(0.5)), vec3<f32>(a));
        let o = vec3<u32>(floor((q * 255.0 + vec3<f32>(floor(a / 2.0))) / a));
        px = o.r | (o.g << 8u) | (o.b << 16u) | (u32(floor((a * 255.0 + 16384.0) / 32768.0)) << 24u);
    }
    return px;
}
fn paper_wrap(v: i32, n: i32) -> i32 {
    let r = v % n;
    return select(r, r + n, r < 0);
}
fn paper_level(lv: u32, tx: f32, ty: f32) -> vec3<f32> {
    let base = 16u + lv * 4u;
    let off = u32(paper_meta[base]);
    let w = max(i32(paper_meta[base + 1u]), 1);
    let h = max(i32(paper_meta[base + 2u]), 1);
    let xf = floor(tx);
    let yf = floor(ty);
    let fx = tx - xf;
    let fy = ty - yf;
    let x0 = paper_wrap(i32(xf), w);
    let x1 = paper_wrap(x0 + 1, w);
    let y0 = paper_wrap(i32(yf), h);
    let y1 = paper_wrap(y0 + 1, h);
    let o00 = off + u32((y0 * w + x0) * 3);
    let o10 = off + u32((y0 * w + x1) * 3);
    let o01 = off + u32((y1 * w + x0) * 3);
    let o11 = off + u32((y1 * w + x1) * 3);
    let a = vec3<f32>(paper_meta[o00], paper_meta[o00 + 1u], paper_meta[o00 + 2u]);
    let b = vec3<f32>(paper_meta[o10], paper_meta[o10 + 1u], paper_meta[o10 + 2u]);
    let c = vec3<f32>(paper_meta[o01], paper_meta[o01 + 1u], paper_meta[o01 + 2u]);
    let d = vec3<f32>(paper_meta[o11], paper_meta[o11 + 1u], paper_meta[o11 + 2u]);
    let top = a + (b - a) * fx;
    let bot = c + (d - c) * fx;
    return top + (bot - top) * fy;
}
fn paper_mark(x: f32, y: f32) -> vec3<f32> {
    let inv = paper_meta[0];
    let pc = paper_meta[1];
    let ps = paper_meta[2];
    let cx = paper_meta[3];
    let cy = paper_meta[4];
    let dx = x - cx;
    let dy = y - cy;
    let rx = dx * pc + dy * ps;
    let ry = -dx * ps + dy * pc;
    let tx = (rx + cx) * inv - 0.5;
    let ty = (ry + cy) * inv - 0.5;
    let l0 = u32(paper_meta[7]);
    let l1 = u32(paper_meta[8]);
    let f = paper_meta[9];
    let c0 = paper_level(l0, tx, ty);
    if (l1 == l0 || f <= 0.0) { return c0; }
    let c1 = paper_level(l1, tx, ty);
    return c0 + (c1 - c0) * f;
}
fn paper_curve(ch: u32, x: f32) -> f32 {
    let t = clamp(x, 0.0, 1.0) * 255.0;
    let i = min(u32(floor(t)), 254u);
    let f = t - f32(i);
    let base = ch * 256u + i;
    let a = paper_lut[base];
    let b = paper_lut[base + 1u];
    return a + (b - a) * f;
}
fn paper_apply_rgb(rgb: vec3<f32>, x: f32, y: f32) -> vec3<f32> {
    let mk = paper_mark(x, y);
    let m = vec3<f32>(paper_curve(0u, mk.r), paper_curve(1u, mk.g), paper_curve(2u, mk.b));
    return max(rgb + m - vec3<f32>(1.0), vec3<f32>(0.0));
}
fn shade_paper(range: vec2<u32>, lx: u32, ly: u32, kx: i32, ky: i32) -> u32 {
    let px = shade(range, lx, ly);
    var r = f32(px & 255u);
    var g = f32((px >> 8u) & 255u);
    var b = f32((px >> 16u) & 255u);
    var a = (px >> 24u) & 255u;
    if (a > 0u && p.pad1 != 0u) {
        let x = f32(kx * 64 + i32(lx)) + 0.5;
        let y = f32(ky * 64 + i32(ly)) + 0.5;
        let rgb = paper_apply_rgb(vec3<f32>(r, g, b) * (1.0 / 255.0), x, y);
        let o = min(vec3<u32>(floor(rgb * 255.0 + vec3<f32>(0.5))), vec3<u32>(255u));
        r = f32(o.r);
        g = f32(o.g);
        b = f32(o.b);
    }
    if ((p.flags & 1u) != 0u) {
        let gx = kx * 64 + i32(lx);
        let gy = ky * 64 + i32(ly);
        let odd = (((gx >> 4) + (gy >> 4)) & 1) != 0;
        let bg = select(p.chk0, p.chk1, odd);
        let bg8 = floor(bg.rgb * 255.0 + vec3<f32>(0.5));
        let af = f32(a) * (1.0 / 255.0);
        let inv = 1.0 - af;
        r = floor(r * af + bg8.r * inv + 0.5);
        g = floor(g * af + bg8.g * inv + 0.5);
        b = floor(b * af + bg8.b * inv + 0.5);
        a = 255u;
    }
    return u32(r) | (u32(g) << 8u) | (u32(b) << 16u) | (a << 24u);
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
    let e0 = entries[in.range.x];
    let tkx = bitcast<i32>(e0.kx);
    let tky = bitcast<i32>(e0.ky);
    var rgba = vec4<u32>(0u);
    if (k == 1u) {
        let px = shade_paper(in.range, lx, ly, tkx, tky);
        rgba = vec4<u32>(px & 255u, (px >> 8u) & 255u, (px >> 16u) & 255u, (px >> 24u) & 255u);
    } else {
        var acc = vec4<u32>(0u);
        for (var yy = 0u; yy < k; yy++) {
            for (var xx = 0u; xx < k; xx++) {
                let px = shade_paper(in.range, lx * k + xx, ly * k + yy, tkx, tky);
                acc += vec4<u32>(px & 255u, (px >> 8u) & 255u, (px >> 16u) & 255u, (px >> 24u) & 255u);
            }
        }
        let d = k * k;
        rgba = acc / vec4<u32>(d);
    }
    return vec4<f32>(f32(rgba.r) / 255.0, f32(rgba.g) / 255.0, f32(rgba.b) / 255.0, f32(rgba.a) / 255.0);
}

fn jf(i: u32) -> f32 { return bitcast<f32>(job[i]); }

fn below_mask_k(tbase: u32, mask_res: u32, nslot: u32, nvalid: bool, gx: i32, gy: i32) -> f32 {
    if (mask_res == 4294967295u || !nvalid) { return 1.0; }
    let slot = job[tbase + 2u + mask_res * 9u + nslot];
    if (slot == 4294967295u) { return 1.0; }
    let tx = gx / 64;
    let ty = gy / 64;
    let at = vec2<u32>((slot % 64u) * 64u + u32(gx - tx * 64), ((slot / 64u) % 64u) * 64u + u32(gy - ty * 64));
    let m = textureLoad(atlas, at, slot / 4096u, 0).r;
    return 1.0 - min(f32(m), 16384.0) / 16384.0;
}

@compute @workgroup_size(8, 8, 1)
fn build_padded(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    if (id.z >= nk || id.x >= 84u || id.y >= 84u) { return; }
    let stride = job[3];
    let nbase = 16u + id.z * stride;
    let kx = i32(job[nbase]);
    let ky = i32(job[nbase + 1u]);
    let gx = kx * 64 + i32(id.x) - 10;
    let gy = ky * 64 + i32(id.y) - 10;
    var c = vec4<f32>(0.0);
    if (p.isolate != 1u) { c = vec4<f32>(jf(12u), jf(13u), jf(14u), jf(15u)); }
    var nslot = 0u;
    var nvalid = false;
    if (gx >= 0 && gy >= 0) {
        let tx = gx / 64;
        let ty = gy / 64;
        let nx = tx - (kx - 1);
        let ny = ty - (ky - 1);
        if (nx >= 0 && nx < 3 && ny >= 0 && ny < 3) {
            nslot = u32(ny * 3 + nx);
            nvalid = true;
        }
    }
    let nb = job[1];
    let obase = 16u + nk * stride;
    for (var i = 0u; i < nb; i = i + 1u) {
        let kind = job[obase + i * 8u];
        let a = job[obase + i * 8u + 1u];
        let mode = job[obase + i * 8u + 2u];
        let op = jf(obase + i * 8u + 3u);
        let mr = job[obase + i * 8u + 4u];
        let mk = below_mask_k(nbase, mr, nslot, nvalid, gx, gy);
        if (kind == 3u) {
            if (nvalid && mk > 0.0) {
                let slot = job[nbase + 2u + a * 9u + nslot];
                if (slot != 4294967295u) {
                    let tx = gx / 64;
                    let ty = gy / 64;
                    let at = vec2<u32>((slot % 64u) * 64u + u32(gx - tx * 64), ((slot / 64u) % 64u) * 64u + u32(gy - ty * 64));
                    let v = textureLoad(atlas, at, slot / 4096u, 0);
                    if (v.a != 0u) {
                        c = composite(mode, c, vec4<f32>(v) * (1.0 / 32768.0) * mk, op);
                    }
                }
            }
        } else if (kind == 1u) {
            c = finish_adjust(c, apply_cmyk_fx(c, gx, gy, a), mode, op, mk);
        } else if (kind == 2u) {
            c = finish_adjust(c, apply_halftone_fx(c, gx, gy, a), mode, op, mk);
        } else if (kind == 4u) {
            c = finish_adjust(c, apply_curves(c, a), mode, op, mk);
        } else if (kind == 5u) {
            let a2 = job[obase + i * 8u + 5u];
            c = finish_adjust(c, apply_bc(c, a, a2), mode, op, mk);
        } else if (kind == 6u) {
            c = apply_point_fx(c, mode, op * mk, a);
        }
    }
    padded[id.z * 7056u + id.y * 84u + id.x] = c;
}

fn contrib_pad(cl: f32, c: vec3<f32>, nc: vec3<f32>, w: f32) -> f32 {
    let nl = 0.2126 * nc.r + 0.7152 * nc.g + 0.0722 * nc.b;
    let luma_term = abs(nl - cl) * 2.4;
    let d = nc - c;
    let chroma_sq = dot(d, d);
    let chroma = min(max(sqrt(chroma_sq) * 1.45, luma_term), 1.0);
    let mid = select(chroma, luma_term, chroma_sq * 2.1025 <= luma_term * luma_term * 0.9999);
    return select(mid, 1.0, luma_term >= 1.0) * w;
}

// Рабочая группа 8×8 считает блок 8×8 поля. В общую память (28×28 = 784 vec4 = 12.5 КиБ)
// загружается область поля с запасом 10 px вокруг блока; все 1077 смещений кольца читаются
// из общей памяти, а не из глобального буфера (иначе на 1000-px кисти это десятки ГБ
// трафика L1/L2). Смещение соседа в общей памяти — dy*28 + dx (четвёртая доля tap).
var<workgroup> sh_field: array<vec4<f32>, 784>;

@compute @workgroup_size(8, 8, 1)
fn compute_field(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    let base = min(id.z, nk - 1u) * 7056u;
    let bx = (id.x / 8u) * 8u;
    let by = (id.y / 8u) * 8u;
    let li = (id.y % 8u) * 8u + (id.x % 8u);
    var i = li;
    loop {
        if (i >= 784u) { break; }
        let sx = i % 28u;
        let sy = i / 28u;
        sh_field[i] = padded[base + (by + sy) * 84u + (bx + sx)];
        i = i + 64u;
    }
    workgroupBarrier();
    let count = job[7];
    let weight = jf(8u);
    let gbase = job[5];
    let lx = id.x % 8u;
    let ly = id.y % 8u;
    let ci = (ly + 10u) * 28u + (lx + 10u);
    let c = sh_field[ci];
    let col = c.rgb;
    let cl = 0.2126 * col.r + 0.7152 * col.g + 0.0722 * col.b;
    var a = 0.0; var b = 0.0; var d = 0.0; var e = 0.0;
    var k = 0u;
    loop {
        if (k + 3u < count) {
            let t0 = taps[k];
            let t1 = taps[k + 1u];
            let t2 = taps[k + 2u];
            let t3 = taps[k + 3u];
            a = a + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t0.w))].rgb, t0.z);
            b = b + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t1.w))].rgb, t1.z);
            d = d + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t2.w))].rgb, t2.z);
            e = e + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t3.w))].rgb, t3.z);
            k = k + 4u;
        } else if (k < count) {
            let t0 = taps[k];
            a = a + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t0.w))].rgb, t0.z);
            k = k + 1u;
        } else {
            break;
        }
    }
    let acc = (a + b) + (d + e);
    if (id.z < nk) {
        field_out[(gbase + id.z) * 4096u + id.y * 64u + id.x] = select(0.0, clamp(acc / weight, 0.0, 1.0), c.a > 0.0);
    }
}

fn dplane(base: u32, sw: i32, x: i32, y: i32) -> f32 {
    return dluma[base + u32(y * sw + x)];
}

fn dmicro(base: u32, sw: i32, cx: i32, cy: i32) -> f32 {
    let r0 = dplane(base, sw, cx - 1, cy - 1) + 2.0 * dplane(base, sw, cx, cy - 1) + dplane(base, sw, cx + 1, cy - 1);
    let r1 = dplane(base, sw, cx - 1, cy) + 2.0 * dplane(base, sw, cx, cy) + dplane(base, sw, cx + 1, cy);
    let r2 = dplane(base, sw, cx - 1, cy + 1) + 2.0 * dplane(base, sw, cx, cy + 1) + dplane(base, sw, cx + 1, cy + 1);
    return (r0 + 2.0 * r1 + r2) * 0.0625;
}

fn dsoft_coring(d: f32, tau: f32) -> f32 {
    let ad = abs(d);
    if (ad <= tau) { return d * ad / (2.0 * tau); }
    return select(-(ad - 0.5 * tau), ad - 0.5 * tau, d >= 0.0);
}

fn demboss_lighting(hl: f32, hr: f32, ht: f32, hb: f32) -> f32 {
    let dx = (hr - hl) * 4.0;
    let dy = (hb - ht) * 4.0;
    let inv_len = 1.0 / sqrt(dx * dx + dy * dy + 1.0);
    let light_len = sqrt(0.8 * 0.8 + 1.0);
    let dot = (dy * 0.8 + 1.0) * inv_len / light_len;
    return dsoft_coring(dot - 1.0 / light_len, 0.002);
}

fn dblur(base: u32, sw: i32, cx: i32, cy: i32, n: i32, f: i32) -> f32 {
    var s = dplane(base, sw, cx, cy) * 0.2;
    s += (dplane(base, sw, cx + n, cy) + dplane(base, sw, cx - n, cy) + dplane(base, sw, cx, cy + n) + dplane(base, sw, cx, cy - n)) * 0.1;
    s += (dplane(base, sw, cx + n, cy + n) + dplane(base, sw, cx + n, cy - n) + dplane(base, sw, cx - n, cy + n) + dplane(base, sw, cx - n, cy - n)) * 0.065;
    s += (dplane(base, sw, cx + f, cy) + dplane(base, sw, cx - f, cy) + dplane(base, sw, cx, cy + f) + dplane(base, sw, cx, cy - f)) * 0.055;
    s += (dplane(base, sw, cx + f, cy + f) + dplane(base, sw, cx + f, cy - f) + dplane(base, sw, cx - f, cy + f) + dplane(base, sw, cx - f, cy - f)) * 0.03;
    return s * (1.0 / 1.2);
}

@compute @workgroup_size(8, 8, 1)
fn build_details_luma(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    let sw = job[3];
    if (id.z >= nk || id.x >= sw || id.y >= sw) { return; }
    let nb = job[1];
    let pad = i32(job[2]);
    let stride = job[8];
    let tbase = 16u + id.z * stride;
    let kx = i32(job[tbase]);
    let ky = i32(job[tbase + 1u]);
    let cw = max(i32(job[4]), 1);
    let ch = max(i32(job[5]), 1);
    let paper_luma = jf(6u);
    var gx = clamp(kx * 64 + i32(id.x) - pad, 0, cw - 1);
    var gy = clamp(ky * 64 + i32(id.y) - pad, 0, ch - 1);
    var c = vec4<f32>(0.0);
    if (p.isolate != 1u) { c = vec4<f32>(jf(12u), jf(13u), jf(14u), jf(15u)); }
    let tx = gx / 64;
    let ty = gy / 64;
    let nx = tx - (kx - 1);
    let ny = ty - (ky - 1);
    let nvalid = nx >= 0 && nx < 3 && ny >= 0 && ny < 3;
    let nslot = u32(ny * 3 + nx);
    let obase = 16u + nk * stride;
    for (var i = 0u; i < nb; i = i + 1u) {
        let kind = job[obase + i * 8u];
        let a = job[obase + i * 8u + 1u];
        let mode = job[obase + i * 8u + 2u];
        let op = jf(obase + i * 8u + 3u);
        let mr = job[obase + i * 8u + 4u];
        let mk = below_mask_k(tbase, mr, nslot, nvalid, gx, gy);
        if (kind == 3u) {
            if (nvalid && mk > 0.0) {
                let slot = job[tbase + 2u + a * 9u + nslot];
                if (slot != 4294967295u) {
                    let at = vec2<u32>((slot % 64u) * 64u + u32(gx - tx * 64), ((slot / 64u) % 64u) * 64u + u32(gy - ty * 64));
                    let v = textureLoad(atlas, at, slot / 4096u, 0);
                    if (v.a != 0u) {
                        c = composite(mode, c, vec4<f32>(v) * (1.0 / 32768.0) * mk, op);
                    }
                }
            }
        } else if (kind == 1u) {
            c = finish_adjust(c, apply_cmyk_fx(c, gx, gy, a), mode, op, mk);
        } else if (kind == 2u) {
            c = finish_adjust(c, apply_halftone_fx(c, gx, gy, a), mode, op, mk);
        } else if (kind == 4u) {
            c = finish_adjust(c, apply_curves(c, a), mode, op, mk);
        } else if (kind == 5u) {
            let a2 = job[obase + i * 8u + 5u];
            c = finish_adjust(c, apply_bc(c, a, a2), mode, op, mk);
        } else if (kind == 6u) {
            c = apply_point_fx(c, mode, op * mk, a);
        }
    }
    var l = paper_luma;
    if (c.a > 1e-6) {
        let inv = 1.0 / c.a;
        l = (c.r * inv) * 0.2126 + (c.g * inv) * 0.7152 + (c.b * inv) * 0.0722;
    }
    dluma[id.z * sw * sw + id.y * sw + id.x] = l;
}

@compute @workgroup_size(8, 8, 1)
fn compute_details_field(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    if (id.z >= nk || id.x >= 64u || id.y >= 64u) { return; }
    let pad = i32(job[2]);
    let sw = i32(job[3]);
    let base = id.z * u32(sw * sw);
    let cx = i32(id.x) + pad;
    let cy = i32(id.y) + pad;
    let pb = job[7];
    let q1 = fx[pb + 1u];
    let q2 = fx[pb + 2u];
    let cr = max(i32(q1.w), 1);
    let sr = max(i32(q2.x), 1);
    let fc = max(i32(q2.y), 1);
    let fs = max(i32(q2.z), 1);
    let r0 = dplane(base, sw, cx - 1, cy - 1) + 2.0 * dplane(base, sw, cx, cy - 1) + dplane(base, sw, cx + 1, cy - 1);
    let r1 = dplane(base, sw, cx - 1, cy) + 2.0 * dplane(base, sw, cx, cy) + dplane(base, sw, cx + 1, cy);
    let r2 = dplane(base, sw, cx - 1, cy + 1) + 2.0 * dplane(base, sw, cx, cy + 1) + dplane(base, sw, cx + 1, cy + 1);
    let micro = (r0 + 2.0 * r1 + r2) * 0.0625;
    let emboss = demboss_lighting(
        dmicro(base, sw, cx - 1, cy),
        dmicro(base, sw, cx + 1, cy),
        dmicro(base, sw, cx, cy - 1),
        dmicro(base, sw, cx, cy + 1),
    );
    let clarity = dblur(base, sw, cx, cy, cr, fc);
    let structure = dblur(base, sw, cx, cy, sr, fs);
    let ob = (job[10] + id.z) * 4u;
    let oi = id.y * 64u + id.x;
    field_out[ob * 4096u + oi] = micro;
    field_out[(ob + 1u) * 4096u + oi] = clarity;
    field_out[(ob + 2u) * 4096u + oi] = structure;
    field_out[(ob + 3u) * 4096u + oi] = emboss;
}

fn chain_get(b: u32, idx: u32) -> vec4<f32> {
    if (b == 0u) { return padded[idx]; }
    return chain_b[idx];
}
fn chain_put(b: u32, idx: u32, v: vec4<f32>) {
    if (b == 0u) { padded[idx] = v; } else { chain_b[idx] = v; }
}
fn chain_sample(in_b: u32, base: u32, min_m: i32, kx: i32, ky: i32, ax: i32, ay: i32) -> vec3<f32> {
    let cw = max(i32(job[4]), 1);
    let ch = max(i32(job[5]), 1);
    let x = clamp(ax, 0, cw - 1);
    let y = clamp(ay, 0, ch - 1);
    let rx = x - kx * 64 + i32(job[3]);
    let ry = y - ky * 64 + i32(job[3]);
    let w = i32(job[11]);
    if (rx < 0 || ry < 0 || rx >= w || ry >= w) { return p.bg.rgb; }
    let q = chain_get(in_b, base + u32(ry) * u32(w) + u32(rx));
    if (q.a <= 1e-6) { return p.bg.rgb; }
    return q.rgb / q.a;
}
fn chain_paper_luma() -> f32 {
    return 0.2126 * p.bg.r + 0.7152 * p.bg.g + 0.0722 * p.bg.b;
}
fn chain_luma_at(in_b: u32, base: u32, min_m: i32, kx: i32, ky: i32, ax: i32, ay: i32) -> f32 {
    let cw = max(i32(job[4]), 1);
    let ch = max(i32(job[5]), 1);
    let x = clamp(ax, 0, cw - 1);
    let y = clamp(ay, 0, ch - 1);
    let rx = x - kx * 64 + i32(job[3]);
    let ry = y - ky * 64 + i32(job[3]);
    let w = i32(job[11]);
    if (rx < 0 || ry < 0 || rx >= w || ry >= w) { return chain_paper_luma(); }
    let q = chain_get(in_b, base + u32(ry) * u32(w) + u32(rx));
    if (q.a <= 1e-6) { return chain_paper_luma(); }
    let st = q.rgb / q.a;
    return 0.2126 * st.r + 0.7152 * st.g + 0.0722 * st.b;
}
fn chain_micro(in_b: u32, base: u32, min_m: i32, kx: i32, ky: i32, cx: i32, cy: i32) -> f32 {
    let r0 = chain_luma_at(in_b, base, min_m, kx, ky, cx - 1, cy - 1)
        + 2.0 * chain_luma_at(in_b, base, min_m, kx, ky, cx, cy - 1)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx + 1, cy - 1);
    let r1 = chain_luma_at(in_b, base, min_m, kx, ky, cx - 1, cy)
        + 2.0 * chain_luma_at(in_b, base, min_m, kx, ky, cx, cy)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx + 1, cy);
    let r2 = chain_luma_at(in_b, base, min_m, kx, ky, cx - 1, cy + 1)
        + 2.0 * chain_luma_at(in_b, base, min_m, kx, ky, cx, cy + 1)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx + 1, cy + 1);
    return (r0 + 2.0 * r1 + r2) * 0.0625;
}
fn chain_soft_coring(d: f32, tau: f32) -> f32 {
    let ad = abs(d);
    if (ad <= tau) { return d * ad / (2.0 * tau); }
    return select(-(ad - 0.5 * tau), ad - 0.5 * tau, d >= 0.0);
}
fn chain_emboss_lighting(hl: f32, hr: f32, ht: f32, hb: f32) -> f32 {
    let dx = (hr - hl) * 4.0;
    let dy = (hb - ht) * 4.0;
    let inv_len = 1.0 / sqrt(dx * dx + dy * dy + 1.0);
    let light_len = sqrt(0.8 * 0.8 + 1.0);
    let dot = (dy * 0.8 + 1.0) * inv_len / light_len;
    return chain_soft_coring(dot - 1.0 / light_len, 0.002);
}
fn chain_blur(in_b: u32, base: u32, min_m: i32, kx: i32, ky: i32, cx: i32, cy: i32, n: i32, f: i32) -> f32 {
    var s = chain_luma_at(in_b, base, min_m, kx, ky, cx, cy) * 0.2;
    s += (chain_luma_at(in_b, base, min_m, kx, ky, cx + n, cy)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx - n, cy)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx, cy + n)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx, cy - n)) * 0.1;
    s += (chain_luma_at(in_b, base, min_m, kx, ky, cx + n, cy + n)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx + n, cy - n)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx - n, cy + n)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx - n, cy - n)) * 0.065;
    s += (chain_luma_at(in_b, base, min_m, kx, ky, cx + f, cy)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx - f, cy)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx, cy + f)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx, cy - f)) * 0.055;
    s += (chain_luma_at(in_b, base, min_m, kx, ky, cx + f, cy + f)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx + f, cy - f)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx - f, cy + f)
        + chain_luma_at(in_b, base, min_m, kx, ky, cx - f, cy - f)) * 0.03;
    return s * (1.0 / 1.2);
}
fn chain_details(c: vec4<f32>, base: u32, in_b: u32, min_m: i32, kx: i32, ky: i32, gx: i32, gy: i32, pb: u32) -> vec4<f32> {
    let alpha = c.a;
    if (alpha <= 1e-6) { return c; }
    let inv = 1.0 / alpha;
    let st = c.rgb * inv;
    let base_luma = st.r * 0.2126 + st.g * 0.7152 + st.b * 0.0722;
    let p0 = fx[pb];
    let q1 = fx[pb + 1u];
    let q2 = fx[pb + 2u];
    let sharpness = p0.x;
    let clarity = p0.y;
    let dehaze = p0.z;
    let structure = p0.w;
    let center_amount = q1.x;
    let cr = max(i32(q1.w), 1);
    let sr = max(i32(q2.x), 1);
    let fc = max(i32(q2.y), 1);
    let fs = max(i32(q2.z), 1);
    let emboss_amount = q2.w;
    let r0 = chain_luma_at(in_b, base, min_m, kx, ky, gx - 1, gy - 1)
        + 2.0 * chain_luma_at(in_b, base, min_m, kx, ky, gx, gy - 1)
        + chain_luma_at(in_b, base, min_m, kx, ky, gx + 1, gy - 1);
    let r1 = chain_luma_at(in_b, base, min_m, kx, ky, gx - 1, gy)
        + 2.0 * chain_luma_at(in_b, base, min_m, kx, ky, gx, gy)
        + chain_luma_at(in_b, base, min_m, kx, ky, gx + 1, gy);
    let r2 = chain_luma_at(in_b, base, min_m, kx, ky, gx - 1, gy + 1)
        + 2.0 * chain_luma_at(in_b, base, min_m, kx, ky, gx, gy + 1)
        + chain_luma_at(in_b, base, min_m, kx, ky, gx + 1, gy + 1);
    let micro = (r0 + 2.0 * r1 + r2) * 0.0625;
    var emboss_field = 0.0;
    if (abs(emboss_amount) > 1e-6) {
        emboss_field = chain_emboss_lighting(
            chain_micro(in_b, base, min_m, kx, ky, gx - 1, gy),
            chain_micro(in_b, base, min_m, kx, ky, gx + 1, gy),
            chain_micro(in_b, base, min_m, kx, ky, gx, gy - 1),
            chain_micro(in_b, base, min_m, kx, ky, gx, gy + 1),
        );
    }
    let clarity_blur = chain_blur(in_b, base, min_m, kx, ky, gx, gy, cr, fc);
    let structure_blur = chain_blur(in_b, base, min_m, kx, ky, gx, gy, sr, fs);
    var sharp_delta = 0.0;
    if (abs(sharpness) > 1e-6) {
        let d = base_luma - micro;
        let ad = abs(d);
        let tau = 0.004;
        var cor = d * ad / (2.0 * tau);
        if (ad > tau) {
            cor = select(-(ad - 0.5 * tau), ad - 0.5 * tau, d >= 0.0);
        }
        sharp_delta = clamp(sharpness * 0.55 * cor, -0.15, 0.15);
    }
    var clarity_detail = 0.0;
    if (abs(clarity) > 1e-6 || abs(dehaze) > 1e-6 || abs(center_amount) > 1e-6) {
        clarity_detail = base_luma - clarity_blur;
    }
    var structure_detail = 0.0;
    if (abs(structure) > 1e-6 || abs(dehaze) > 1e-6) {
        structure_detail = base_luma - structure_blur;
    }
    var center_detail = 0.0;
    if (abs(center_amount) > 1e-6) {
        let hc = q1.y * 0.5;
        let vc = q1.z * 0.5;
        let inv_max = 1.0 / max(sqrt(hc * hc + vc * vc), 1.0);
        let dx = f32(gx) + 0.5 - hc;
        let dy = f32(gy) + 0.5 - vc;
        let center_dist = sqrt(dx * dx + dy * dy) * inv_max;
        let t = clamp((center_dist - 0.18) * (1.0 / 0.82), 0.0, 1.0);
        let center_mask = 1.0 - t * t * (3.0 - 2.0 * t);
        center_detail = clarity_detail * (center_amount * 0.9) * (2.0 * center_mask - 1.0);
    }
    let dehaze_lift = dehaze * 0.22 * (0.6 - base_luma);
    var emboss_lift = 0.0;
    if (abs(emboss_amount) > 1e-6) {
        emboss_lift = clamp(emboss_amount * 0.55 * emboss_field, -0.15, 0.15);
    }
    let luma_delta = clarity_detail * (clarity * 0.7 + dehaze * 0.18)
        + structure_detail * (structure * 0.95 + dehaze * 0.24);
    let tgt = clamp(base_luma + sharp_delta + luma_delta + center_detail + dehaze_lift + emboss_lift, 0.0, 1.0);
    var rgb = vec3<f32>(0.0);
    if (base_luma <= 1e-4) {
        let d = tgt - base_luma;
        rgb = clamp(st + vec3<f32>(d), vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        let max_c = max(max(st.r, st.g), st.b);
        var k_max = 1e6;
        if (max_c > 1e-6) { k_max = 1.0 / max_c; }
        let k = clamp(tgt / base_luma, 0.0, k_max);
        rgb = st * k;
    }
    return vec4<f32>(rgb * alpha, alpha);
}
fn chain_tap_ch(in_b: u32, base: u32, min_m: i32, kx: i32, ky: i32, cx: i32, cy: i32, bdx: i32, bdy: i32, ch: u32) -> f32 {
    var s = 0.4 * chain_comp(chain_sample(in_b, base, min_m, kx, ky, cx, cy), ch);
    s += 0.22 * chain_comp(chain_sample(in_b, base, min_m, kx, ky, cx + bdx, cy + bdy), ch);
    s += 0.22 * chain_comp(chain_sample(in_b, base, min_m, kx, ky, cx - bdx, cy - bdy), ch);
    s += 0.08 * chain_comp(chain_sample(in_b, base, min_m, kx, ky, cx + bdx * 2, cy + bdy * 2), ch);
    s += 0.08 * chain_comp(chain_sample(in_b, base, min_m, kx, ky, cx - bdx * 2, cy - bdy * 2), ch);
    return s;
}
fn chain_comp(v: vec3<f32>, ch: u32) -> f32 {
    if (ch == 0u) { return v.r; }
    if (ch == 1u) { return v.g; }
    return v.b;
}
fn chain_mask_k(z: u32, tb: u32, kx: i32, ky: i32, mask_res: u32, gx: i32, gy: i32) -> f32 {
    if (mask_res == 4294967295u) { return 1.0; }
    let cw = max(i32(job[4]), 1);
    let ch = max(i32(job[5]), 1);
    if (gx < 0 || gy < 0 || gx >= cw || gy >= ch) { return 1.0; }
    let side = i32(job[6]);
    let half = (side - 1) / 2;
    let tx = gx / 64;
    let ty = gy / 64;
    let nx = tx - kx + half;
    let ny = ty - ky + half;
    if (nx < 0 || ny < 0 || nx >= side || ny >= side) { return 1.0; }
    let side2 = u32(side * side);
    let slot = chain_slots[z * job[10] + mask_res * side2 + u32(ny * side + nx)];
    if (slot == 4294967295u) { return 1.0; }
    let at = vec2<u32>((slot % 64u) * 64u + u32(gx - tx * 64), ((slot / 64u) % 64u) * 64u + u32(gy - ty * 64));
    let m = textureLoad(atlas, at, slot / 4096u, 0).r;
    return 1.0 - min(f32(m), 16384.0) / 16384.0;
}
fn chain_chroma(c: vec4<f32>, base: u32, in_b: u32, min_m: i32, kx: i32, ky: i32, gx: i32, gy: i32, pb: u32, mode: u32, op: f32, mask_k: f32) -> vec4<f32> {
    if (c.a <= 1e-6 || op <= 0.0 || mask_k <= 0.0) { return c; }
    let p0 = fx[pb];
    let p1 = fx[pb + 1u];
    let strength = p0.x;
    if (strength <= 1e-6) { return c; }
    let edge_sharpen = p0.y;
    let cos = p0.z;
    let sin = p0.w;
    let corner_boost = p1.x;
    let dynamic_blur = p1.y;
    let base_offset = max(strength / 100.0 * 48.0, 0.25);
    let cw = max(i32(job[4]), 1);
    let ch = max(i32(job[5]), 1);
    let base_rgb = chain_sample(in_b, base, min_m, kx, ky, gx, gy);
    let center_luma = base_rgb.r * 0.299 + base_rgb.g * 0.587 + base_rgb.b * 0.114;
    var edge_mask = 0.0;
    if (edge_sharpen > 1e-6) {
        let l = chain_sample(in_b, base, min_m, kx, ky, gx - 1, gy);
        let r = chain_sample(in_b, base, min_m, kx, ky, gx + 1, gy);
        let u = chain_sample(in_b, base, min_m, kx, ky, gx, gy - 1);
        let d = chain_sample(in_b, base, min_m, kx, ky, gx, gy + 1);
        let gx_l = abs((r.r * 0.299 + r.g * 0.587 + r.b * 0.114) - (l.r * 0.299 + l.g * 0.587 + l.b * 0.114));
        let gy_l = abs((d.r * 0.299 + d.g * 0.587 + d.b * 0.114) - (u.r * 0.299 + u.g * 0.587 + u.b * 0.114));
        edge_mask = clamp((gx_l + gy_l) * 1.75, 0.0, 1.0);
    }
    let edge_distance = min(min(gx, gy), min(max(cw - 1 - gx, 0), max(ch - 1 - gy, 0)));
    let edge_t = 1.0 - clamp(f32(edge_distance) / (f32(min(cw, ch)) * 0.5), 0.0, 1.0);
    let edge_norm = edge_t * edge_t * (3.0 - 2.0 * edge_t);
    let offset_scale = 1.0 + edge_mask * edge_sharpen * 1.5 + edge_norm * corner_boost * 5.25;
    let dxi = i32(round(cos * base_offset * offset_scale));
    let dyi = i32(round(sin * base_offset * offset_scale));
    let rx = gx + dxi;
    let ry = gy + dyi;
    let bx = gx - dxi;
    let by = gy - dyi;
    let highlight0 = clamp((center_luma - 0.55) / 0.45, 0.0, 1.0);
    let highlight = highlight0 * highlight0 * (3.0 - 2.0 * highlight0);
    let blur_radius = base_offset * dynamic_blur * (0.35 + highlight * 1.85);
    var rgb = vec3<f32>(0.0);
    if (blur_radius <= 0.45) {
        rgb = vec3<f32>(chain_sample(in_b, base, min_m, kx, ky, rx, ry).r, base_rgb.g, chain_sample(in_b, base, min_m, kx, ky, bx, by).b);
    } else {
        let bdx = i32(round(cos * blur_radius));
        let bdy = i32(round(sin * blur_radius));
        let r = chain_tap_ch(in_b, base, min_m, kx, ky, rx, ry, bdx, bdy, 0u);
        let b = chain_tap_ch(in_b, base, min_m, kx, ky, bx, by, bdx, bdy, 2u);
        let g_blur = chain_tap_ch(in_b, base, min_m, kx, ky, gx, gy, bdx, bdy, 1u);
        let mixv = clamp(dynamic_blur * (0.15 + highlight * 0.4), 0.0, 1.0);
        rgb = vec3<f32>(r, base_rgb.g + (g_blur - base_rgb.g) * mixv, b);
    }
    let adj = vec4<f32>(rgb * c.a, c.a);
    return finish_adjust(c, adj, mode, op, mask_k);
}

@compute @workgroup_size(8, 8, 1)
fn chain_fill(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    let w = i32(job[11]);
    if (id.z >= nk || i32(id.x) >= w || i32(id.y) >= w) { return; }
    var c = vec4<f32>(0.0);
    if (p.isolate != 1u) { c = p.bg; }
    let tb = job[8] + id.z * 2u;
    let kx = bitcast<i32>(job[tb]);
    let ky = bitcast<i32>(job[tb + 1u]);
    let gx = kx * 64 - i32(job[3]) + i32(id.x);
    let gy = ky * 64 - i32(job[3]) + i32(id.y);
    if ((p.flags & 2u) != 0u) {
        let odd = (((gx >> 4) + (gy >> 4)) & 1) != 0;
        c = select(p.chk0, p.chk1, odd);
    }
    padded[id.z * job[12] + id.y * u32(w) + id.x] = c;
}
fn chain_apply_lineart(id: vec3<u32>, ob: u32, nk: u32) {
    if (id.z >= nk) { return; }
    let wout = i32(job[ob + 11u]);
    let in_b = job[ob + 8u];
    let out_b = job[ob + 9u];
    let mout = i32(job[ob + 13u]);
    let wmax = i32(job[11]);
    let tb = job[8] + id.z * 2u;
    let kx = bitcast<i32>(job[tb]);
    let ky = bitcast<i32>(job[tb + 1u]);
    let base = id.z * job[12];
    let fo = i32(job[3]) - mout;
    let bx = (id.x / 8u) * 8u;
    let by = (id.y / 8u) * 8u;
    let li = (id.y % 8u) * 8u + (id.x % 8u);
    let in_min = fo - 10;
    let in_max = fo + wout - 1 + 10;
    var i = li;
    loop {
        if (i >= 784u) { break; }
        let sx = i32(i % 28u);
        let sy = i32(i / 28u);
        let fxi = clamp(in_min + i32(bx) + sx, in_min, in_max);
        let fyi = clamp(in_min + i32(by) + sy, in_min, in_max);
        sh_field[i] = chain_get(in_b, base + u32(fyi) * u32(wmax) + u32(fxi));
        i = i + 64u;
    }
    workgroupBarrier();
    if (id.x >= u32(wout) || id.y >= u32(wout)) { return; }
    let lx = id.x % 8u;
    let ly = id.y % 8u;
    let ci = (ly + 10u) * 28u + (lx + 10u);
    let idx = base + u32(fo + i32(id.y)) * u32(wmax) + u32(fo + i32(id.x));
    let c = chain_get(in_b, idx);
    let la_base = job[ob + 1u];
    let lmeta = fx[la_base + 3u];
    let taps_off = u32(lmeta.x);
    let count = u32(lmeta.y);
    let weight = lmeta.z;
    let cc = sh_field[ci];
    let col = cc.rgb;
    let cl = 0.2126 * col.r + 0.7152 * col.g + 0.0722 * col.b;
    var a = 0.0; var b = 0.0; var d = 0.0; var e = 0.0;
    var k = 0u;
    loop {
        if (k + 3u < count) {
            let t0 = taps[taps_off + k];
            let t1 = taps[taps_off + k + 1u];
            let t2 = taps[taps_off + k + 2u];
            let t3 = taps[taps_off + k + 3u];
            a = a + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t0.w))].rgb, t0.z);
            b = b + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t1.w))].rgb, t1.z);
            d = d + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t2.w))].rgb, t2.z);
            e = e + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t3.w))].rgb, t3.z);
            k = k + 4u;
        } else if (k < count) {
            let t0 = taps[taps_off + k];
            a = a + contrib_pad(cl, col, sh_field[u32(i32(ci) + i32(t0.w))].rgb, t0.z);
            k = k + 1u;
        } else {
            break;
        }
    }
    let acc = (a + b) + (d + e);
    let max_diff = select(0.0, clamp(acc / weight, 0.0, 1.0), cc.a > 0.0);
    let adj = apply_lineart_field(c, max_diff, la_base);
    let gx = kx * 64 - mout + i32(id.x);
    let gy = ky * 64 - mout + i32(id.y);
    let mk = chain_mask_k(id.z, tb, kx, ky, job[ob + 14u], gx, gy);
    chain_put(out_b, idx, finish_adjust(c, adj, job[ob + 3u], bitcast<f32>(job[ob + 4u]), mk));
}
fn apply_binary(top: vec4<f32>, raw: u32) -> vec4<f32> {
    if ((raw & 0x10000u) == 0u) { return top; }
    let t = f32(((raw & 0xFFu) * 16384u) / 100u);
    let q = floor(clamp(top, vec4<f32>(0.0), vec4<f32>(1.0)) * 16384.0 + vec4<f32>(0.5));
    return select(vec4<f32>(0.0), vec4<f32>(1.0), q > vec4<f32>(t));
}
fn apply_overlay(top: vec4<f32>, packed: u32) -> vec4<f32> {
    if (packed == 0u) { return top; }
    let k = f32((packed >> 24u) & 0xFFu) / 100.0;
    let col = vec3<f32>(f32(packed & 0xFFu), f32((packed >> 8u) & 0xFFu), f32((packed >> 16u) & 0xFFu)) / 255.0;
    return vec4<f32>(top.rgb + (col * top.a - top.rgb) * k, top.a);
}
fn fringe_sq14(v: i32) -> i32 {
    return ((2 * v) * (2 * v)) >> 16;
}
fn fringe_dense_q14(p: vec4<i32>, gray: bool) -> vec4<i32> {
    let one = 0x4000;
    let mn = min(min(p.x, p.y), p.z);
    let mx = max(max(p.x, p.y), p.z);
    let d = select(0, (mx - mn) >> 3, gray);
    let cp0 = max(p.x - d, 0);
    let cp1 = max(p.y - d, 0);
    let cp2 = max(p.z - d, 0);
    let a = p.w;
    let col0 = 2 * cp0 - min(a >> 1, min(2 * (mx - cp0), 0x7fff));
    let col1 = 2 * cp1 - min(a >> 1, min(2 * (mx - cp1), 0x7fff));
    let col2 = 2 * cp2 - min(a >> 1, min(2 * (mx - cp2), 0x7fff));
    let alpha = a + ((min(a, mx) + a) >> 1);
    let e = max(alpha - one, 0);
    return vec4<i32>(col0 - e, col1 - e, col2 - e, alpha - e);
}
fn fringe_mult_q14(p: vec4<i32>) -> vec4<i32> {
    let t = 0x4000 - p.w;
    let q = fringe_sq14(t);
    return vec4<i32>(
        max(fringe_sq14(p.x + t) - q, 0),
        max(fringe_sq14(p.y + t) - q, 0),
        max(fringe_sq14(p.z + t) - q, 0),
        max(fringe_sq14(p.w + t) - q, 0),
    );
}
fn fringe_ver1_q14(p: vec4<i32>) -> vec4<i32> {
    let a = p.w;
    let short = max(2 * a - 3 * p.x, 0) + max(2 * a - 3 * p.y, 0) + max(2 * a - 3 * p.z, 0);
    let col0 = max(max(3 * p.x - 2 * a, 0) - (short >> 2), 0);
    let col1 = max(max(3 * p.y - 2 * a, 0) - (short >> 2), 0);
    let col2 = max(max(3 * p.z - 2 * a, 0) - (short >> 2), 0);
    return vec4<i32>(col0, col1, col2, 2 * a);
}
fn fringe_toward_q14(p: vec4<i32>, dst: vec4<i32>, w: i32) -> vec4<i32> {
    let one = 0x4000;
    return vec4<i32>(
        p.x + (((clamp(dst.x, 0, one) - p.x) * w) >> 14),
        p.y + (((clamp(dst.y, 0, one) - p.y) * w) >> 14),
        p.z + (((clamp(dst.z, 0, one) - p.z) * w) >> 14),
        p.w + (((clamp(dst.w, 0, one) - p.w) * w) >> 14),
    );
}
fn fringe_px(p: vec4<i32>, e: i32, w: i32, s: i32, code: i32) -> vec4<i32> {
    let one = 0x4000;
    let xx = 2 * (one - (w >> 1));
    let soft = one - ((xx * xx) >> 16);
    if (code == 2) {
        let kk = min(2 * soft, 0x7fff);
        let mx = max(max(p.x, p.y), p.z);
        let m3 = min(kk, p.w);
        let alpha = p.w + m3;
        let ex = max(alpha - one, 0);
        let col0 = clamp(p.x - (((mx - p.x) * kk) >> 14) + (m3 - (m3 >> 1)) - ex, 0, one);
        let col1 = clamp(p.y - (((mx - p.y) * kk) >> 14) + (m3 - (m3 >> 1)) - ex, 0, one);
        let col2 = clamp(p.z - (((mx - p.z) * kk) >> 14) + (m3 - (m3 >> 1)) - ex, 0, one);
        return vec4<i32>(col0, col1, col2, clamp(alpha, 0, one));
    } else if (code == 3) {
        let k = min(4 * soft, 0x7fff);
        let t = fringe_mult_q14(p);
        return vec4<i32>(
            clamp(p.x + (((clamp(t.x, 0, one) - p.x) * k) >> 14), 0, one),
            clamp(p.y + (((clamp(t.y, 0, one) - p.y) * k) >> 14), 0, one),
            clamp(p.z + (((clamp(t.z, 0, one) - p.z) * k) >> 14), 0, one),
            clamp(p.w + (((clamp(t.w, 0, one) - p.w) * k) >> 14), 0, one),
        );
    } else if (code == 4) {
        let w1 = (e * s) >> 16;
        let t = fringe_ver1_q14(p);
        return vec4<i32>(
            max(p.x + ((((clamp(t.x, 0, one) - p.x) * w1) >> 16) << 2), 0),
            max(p.y + ((((clamp(t.y, 0, one) - p.y) * w1) >> 16) << 2), 0),
            max(p.z + ((((clamp(t.z, 0, one) - p.z) * w1) >> 16) << 2), 0),
            max(p.w + ((((clamp(t.w, 0, one) - p.w) * w1) >> 16) << 2), 0),
        );
    }
    return fringe_toward_q14(p, fringe_dense_q14(p, code == 0), w);
}
fn fringe_alpha_at(zi: u32, raw_res: u32, kx: i32, ky: i32, half: i32, side: i32, side2: u32, jstride: u32, gx: i32, gy: i32, cw: i32, ch: i32) -> i32 {
    let cx = clamp(gx, 0, cw - 1);
    let cy = clamp(gy, 0, ch - 1);
    let tx = cx / 64;
    let ty = cy / 64;
    let nx = tx - kx + half;
    let ny = ty - ky + half;
    if (nx < 0 || ny < 0 || nx >= side || ny >= side) { return 0; }
    let slot = chain_slots[zi * jstride + raw_res * side2 + u32(ny * side + nx)];
    if (slot == 4294967295u) { return 0; }
    let at = vec2<u32>((slot % 64u) * 64u + u32(cx - tx * 64), ((slot / 64u) % 64u) * 64u + u32(cy - ty * 64));
    let v = textureLoad(atlas, at, slot / 4096u, 0);
    return (i32(v.a) + 1) >> 1;
}
fn apply_fringe_layer(top: vec4<f32>, meta_idx: u32, raw_res: u32, zi: u32, kx: i32, ky: i32, half: i32, side: i32, side2: u32, jstride: u32, gx: i32, gy: i32, cw: i32, ch: i32) -> vec4<f32> {
    if (top.a <= 0.0) { return top; }
    let m = fx[meta_idx];
    let r = i32(m.x);
    let s2 = i32(m.y);
    let code = i32(m.z);
    let n = 2 * r + 1;
    let k = 1.0 / f32(n);
    var vsum = 0;
    var dx = -r;
    loop {
        if (dx > r) { break; }
        let ax = clamp(gx + dx, 0, cw - 1);
        var colsum = 0;
        var dy = -r;
        loop {
            if (dy > r) { break; }
            let ay = clamp(gy + dy, 0, ch - 1);
            let av = fringe_alpha_at(zi, raw_res, kx, ky, half, side, side2, jstride, ax, ay, cw, ch);
            colsum = colsum + select(0, av + 0x800, av > 0);
            dy = dy + 1;
        }
        vsum = vsum + i32(f32(colsum) * k);
        dx = dx + 1;
    }
    let blur = i32(f32(vsum) * k);
    let cv = fringe_alpha_at(zi, raw_res, kx, ky, half, side, side2, jstride, gx, gy, cw, ch);
    let center = select(0, cv + 0x800, cv > 0);
    let e = clamp(8 * (center - blur - 32), 0, 0x7fff);
    if (e == 0) { return top; }
    let w = (e * s2) >> 16;
    let p = vec4<i32>(i32(round(top.x * 16384.0)), i32(round(top.y * 16384.0)), i32(round(top.z * 16384.0)), i32(round(top.w * 16384.0)));
    let o = fringe_px(p, e, w, s2 / 2, code);
    return vec4<f32>(f32(o.x) / 16384.0, f32(o.y) / 16384.0, f32(o.z) / 16384.0, f32(o.w) / 16384.0);
}
@compute @workgroup_size(8, 8, 1)
fn chain_apply(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    let opi = chain_stage.op;
    let ob = 16u + opi * 16u;
    let kind = job[ob];
    if (kind == 9u) {
        chain_apply_lineart(id, ob, nk);
        return;
    }
    let wout = i32(job[ob + 11u]);
    if (id.z >= nk || i32(id.x) >= wout || i32(id.y) >= wout) { return; }
    let in_b = job[ob + 8u];
    let out_b = job[ob + 9u];
    let min_m = i32(job[ob + 12u]);
    let mout = i32(job[ob + 13u]);
    let wmax = i32(job[11]);
    let tb = job[8] + id.z * 2u;
    let kx = bitcast<i32>(job[tb]);
    let ky = bitcast<i32>(job[tb + 1u]);
    let gx = kx * 64 - mout + i32(id.x);
    let gy = ky * 64 - mout + i32(id.y);
    let inset = u32(i32(job[3]) - mout);
    let base = id.z * job[12];
    let idx = base + (id.y + inset) * u32(wmax) + (id.x + inset);
    var c = chain_get(in_b, idx);
    let side = i32(job[6]);
    let half = (side - 1) / 2;
    let side2 = u32(side * side);
    let jstride = job[10];
    let mask_res = job[ob + 14u];
    let mk = chain_mask_k(id.z, tb, kx, ky, mask_res, gx, gy);
    if (kind == 1u) {
        let cw = max(i32(job[4]), 1);
        let ch = max(i32(job[5]), 1);
        if (gx >= 0 && gy >= 0 && gx < cw && gy < ch && mk > 0.0) {
            let tx = gx / 64;
            let ty = gy / 64;
            let nx = tx - kx + half;
            let ny = ty - ky + half;
            if (nx >= 0 && nx < side && ny >= 0 && ny < side) {
                let slot = chain_slots[id.z * jstride + job[ob + 1u] * side2 + u32(ny * side + nx)];
                if (slot != 4294967295u) {
                    let at = vec2<u32>((slot % 64u) * 64u + u32(gx - tx * 64), ((slot / 64u) % 64u) * 64u + u32(gy - ty * 64));
                    let v = textureLoad(atlas, at, slot / 4096u, 0);
                    if (v.a != 0u) {
                        var top = vec4<f32>(v) * p.one * mk;
                        if (job[ob + 4u] != 0u) {
                            top = apply_fringe_layer(top, job[ob + 4u] - 1u, job[ob + 7u], id.z, kx, ky, half, side, side2, jstride, gx, gy, cw, ch);
                        }
                        top = apply_binary(top, job[ob + 5u]);
                        top = apply_overlay(top, job[ob + 6u]);
                        c = composite(job[ob + 2u], c, top, bitcast<f32>(job[ob + 3u]));
                    }
                }
            }
        }
    } else if (kind == 2u) {
        c = finish_adjust(c, apply_cmyk_fx(c, gx, gy, job[ob + 1u]), job[ob + 2u], bitcast<f32>(job[ob + 3u]), mk);
    } else if (kind == 3u) {
        c = finish_adjust(c, apply_halftone_fx(c, gx, gy, job[ob + 1u]), job[ob + 2u], bitcast<f32>(job[ob + 3u]), mk);
    } else if (kind == 4u) {
        c = finish_adjust(c, apply_curves(c, job[ob + 1u]), job[ob + 2u], bitcast<f32>(job[ob + 3u]), mk);
    } else if (kind == 5u) {
        c = finish_adjust(c, apply_bc(c, job[ob + 1u], job[ob + 4u]), job[ob + 2u], bitcast<f32>(job[ob + 3u]), mk);
    } else if (kind == 6u) {
        c = apply_point_fx(c, job[ob + 2u], bitcast<f32>(job[ob + 3u]) * mk, job[ob + 1u]);
    } else if (kind == 7u) {
        let adj = chain_details(c, base, in_b, min_m, kx, ky, gx, gy, job[ob + 1u]);
        c = finish_adjust(c, adj, job[ob + 3u], bitcast<f32>(job[ob + 4u]), mk);
    } else if (kind == 8u) {
        c = chain_chroma(c, base, in_b, min_m, kx, ky, gx, gy, job[ob + 1u], job[ob + 3u], bitcast<f32>(job[ob + 4u]), mk);
    } else if (kind == 10u) {
        let cw = max(i32(job[4]), 1);
        let ch = max(i32(job[5]), 1);
        let base_res = job[ob + 1u];
        let tx = gx / 64;
        let ty = gy / 64;
        let nx = tx - kx + half;
        let ny = ty - ky + half;
        var src = vec4<f32>(0.0);
        if (gx >= 0 && gy >= 0 && gx < cw && gy < ch && nx >= 0 && nx < side && ny >= 0 && ny < side) {
            let slot = chain_slots[id.z * jstride + base_res * side2 + u32(ny * side + nx)];
            if (slot != 4294967295u) {
                let at = vec2<u32>((slot % 64u) * 64u + u32(gx - tx * 64), ((slot / 64u) % 64u) * 64u + u32(gy - ty * 64));
                let v = textureLoad(atlas, at, slot / 4096u, 0);
                if (v.a != 0u) {
                    src = vec4<f32>(v) * p.one * mk;
                }
            }
        }
        if (job[ob + 15u] != 0u) {
            src = apply_fringe_layer(src, job[ob + 15u] - 1u, job[ob + 7u], id.z, kx, ky, half, side, side2, jstride, gx, gy, cw, ch);
        } else {
            src = apply_binary(src, job[ob + 7u]);
        }
        src = apply_overlay(src, job[ob + 6u]);
        let moff = job[ob + 4u];
        let cnt = job[ob + 5u];
        for (var ci = 0u; ci < cnt; ci++) {
            if (src.a <= 0.0) { break; }
            let rec = fx[moff + ci * 2u];
            let rec2 = fx[moff + ci * 2u + 1u];
            let res = bitcast<u32>(rec.x);
            let mraw = bitcast<u32>(rec.y);
            let cmode = mraw & 0x3Fu;
            let braw = select(0u, 0x10000u | ((mraw >> 8u) & 0xFFu), (mraw & 0x80u) != 0u);
            let craw = bitcast<u32>(rec2.x);
            let cfm = bitcast<u32>(rec2.y);
            let cop = bitcast<f32>(rec.z);
            let cmask = bitcast<u32>(rec.w);
            let cmk = chain_mask_k(id.z, tb, kx, ky, cmask, gx, gy);
            if (cmk <= 0.0) { continue; }
            let cslot = chain_slots[id.z * jstride + res * side2 + u32(ny * side + nx)];
            if (cslot == 4294967295u) { continue; }
            let cat = vec2<u32>((cslot % 64u) * 64u + u32(gx - tx * 64), ((cslot / 64u) % 64u) * 64u + u32(gy - ty * 64));
            let cv = textureLoad(atlas, cat, cslot / 4096u, 0);
            var top = vec4<f32>(cv) * p.one * cmk;
            if (cfm != 0u) {
                top = apply_fringe_layer(top, cfm - 1u, craw, id.z, kx, ky, half, side, side2, jstride, gx, gy, cw, ch);
            } else {
                top = apply_binary(top, braw);
            }
            if (top.a <= 0.0) { continue; }
            let st = src.rgb / src.a;
            let mixed = composite(cmode, vec4<f32>(st, 1.0), top, cop);
            src = vec4<f32>(mixed.rgb * src.a, src.a);
        }
        c = composite(job[ob + 2u], c, src, bitcast<f32>(job[ob + 3u]));
    }
    chain_put(out_b, idx, c);
}
@compute @workgroup_size(8, 8, 1)
fn chain_out(@builtin(global_invocation_id) id: vec3<u32>) {
    let nk = job[0];
    if (id.z >= nk || id.x >= 64u || id.y >= 64u) { return; }
    let z = id.z;
    let tb = job[8] + z * 2u;
    let kx = bitcast<i32>(job[tb]);
    let ky = bitcast<i32>(job[tb + 1u]);
    let gx = kx * 64 + i32(id.x);
    let gy = ky * 64 + i32(id.y);
    let wmax = u32(job[11]);
    let inset = job[3];
    var c = chain_get(job[15], z * job[12] + (id.y + inset) * wmax + (id.x + inset));
    if (p.isolate != 0u && p.bg.a > 0.0) { c = vec4<f32>(c.rgb + p.bg.rgb * (1.0 - c.a), 1.0); }
    let a = floor(clamp(c.a, 0.0, 1.0) * 32768.0 + 0.5);
    var r = 0.0;
    var g = 0.0;
    var b = 0.0;
    var a8 = 0u;
    if (a > 0.0) {
        let q = min(floor(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * 32768.0 + vec3<f32>(0.5)), vec3<f32>(a));
        let o = vec3<f32>(floor((q * 255.0 + vec3<f32>(floor(a / 2.0))) / a));
        r = o.r;
        g = o.g;
        b = o.b;
        a8 = u32(floor((a * 255.0 + 16384.0) / 32768.0));
    }
    if (a8 > 0u && p.pad1 != 0u) {
        let rgb = paper_apply_rgb(vec3<f32>(r, g, b) * (1.0 / 255.0), f32(gx) + 0.5, f32(gy) + 0.5);
        let o = min(vec3<u32>(floor(rgb * 255.0 + vec3<f32>(0.5))), vec3<u32>(255u));
        r = f32(o.r);
        g = f32(o.g);
        b = f32(o.b);
    }
    if ((p.flags & 1u) != 0u) {
        let odd = (((gx >> 4) + (gy >> 4)) & 1) != 0;
        let bg = select(p.chk0, p.chk1, odd);
        let bg8 = floor(bg.rgb * 255.0 + vec3<f32>(0.5));
        let af = f32(a8) * (1.0 / 255.0);
        let inv = 1.0 - af;
        r = floor(r * af + bg8.r * inv + 0.5);
        g = floor(g * af + bg8.g * inv + 0.5);
        b = floor(b * af + bg8.b * inv + 0.5);
        a8 = 255u;
    }
    let px = u32(r) | (u32(g) << 8u) | (u32(b) << 16u) | (a8 << 24u);
    chain_out_arr[z * 4096u + id.y * 64u + id.x] = px;
}
// ---- Выделенный быстрый путь «色散» (хроматической аберрации) ----
// Нижняя часть стопки считается один раз на плитку в f32-кэш (binding 7), сама «色散»
// читает готовые соседние плитки кэша по таблице слотов из job (binding 9) и пишет
// упакованные пиксели в chain_out_arr (binding 18). Формулы совпадают с chain_chroma
// и chain_out один в один.
fn chroma_fast_mask(slot: u32, lx: u32, ly: u32) -> f32 {
    if (slot == 4294967295u) { return 1.0; }
    let at = vec2<u32>((slot % 64u) * 64u + lx, ((slot / 64u) % 64u) * 64u + ly);
    let m = textureLoad(atlas, at, slot / 4096u, 0).r;
    return 1.0 - min(f32(m), 16384.0) / 16384.0;
}
fn chroma_fast_val(slot: u32, lx: i32, ly: i32) -> vec3<f32> {
    if (slot == 4294967295u) { return p.bg.rgb; }
    let q = padded[slot * 4096u + u32(ly) * 64u + u32(lx)];
    if (q.a <= 1e-6) { return p.bg.rgb; }
    return q.rgb / q.a;
}
fn chroma_fast_sample(kx: i32, ky: i32, side: i32, half: i32, table: u32, ax: i32, ay: i32) -> vec3<f32> {
    let cw = max(i32(job[3]), 1);
    let ch = max(i32(job[4]), 1);
    let x = clamp(ax, 0, cw - 1);
    let y = clamp(ay, 0, ch - 1);
    let tx = x / 64;
    let ty = y / 64;
    let nx = tx - kx + half;
    let ny = ty - ky + half;
    if (nx < 0 || ny < 0 || nx >= side || ny >= side) { return p.bg.rgb; }
    let slot = job[table + u32(ny * side + nx)];
    return chroma_fast_val(slot, x - tx * 64, y - ty * 64);
}
fn chroma_fast_comp(v: vec3<f32>, ch: u32) -> f32 {
    if (ch == 0u) { return v.r; }
    if (ch == 1u) { return v.g; }
    return v.b;
}
fn chroma_fast_tap(kx: i32, ky: i32, side: i32, half: i32, table: u32, cx: i32, cy: i32, bdx: i32, bdy: i32, ch: u32) -> f32 {
    var s = 0.4 * chroma_fast_comp(chroma_fast_sample(kx, ky, side, half, table, cx, cy), ch);
    s += 0.22 * chroma_fast_comp(chroma_fast_sample(kx, ky, side, half, table, cx + bdx, cy + bdy), ch);
    s += 0.22 * chroma_fast_comp(chroma_fast_sample(kx, ky, side, half, table, cx - bdx, cy - bdy), ch);
    s += 0.08 * chroma_fast_comp(chroma_fast_sample(kx, ky, side, half, table, cx + bdx * 2, cy + bdy * 2), ch);
    s += 0.08 * chroma_fast_comp(chroma_fast_sample(kx, ky, side, half, table, cx - bdx * 2, cy - bdy * 2), ch);
    return s;
}
@compute @workgroup_size(8, 8, 1)
fn chroma_fast_main(@builtin(global_invocation_id) id: vec3<u32>) {
    let nt = job[0];
    if (id.z >= nt || id.x >= 64u || id.y >= 64u) { return; }
    let z = id.z;
    let mb = 16u + z * 8u;
    let kx = bitcast<i32>(job[mb]);
    let ky = bitcast<i32>(job[mb + 1u]);
    let mode = job[mb + 2u];
    let op = bitcast<f32>(job[mb + 3u]);
    let mask_slot = job[mb + 4u];
    let table = job[mb + 5u];
    let tslot = job[mb + 6u];
    let side = i32(job[1]);
    let half = i32(job[2]);
    let gx = kx * 64 + i32(id.x);
    let gy = ky * 64 + i32(id.y);
    let c0 = padded[tslot * 4096u + id.y * 64u + id.x];
    let mk = chroma_fast_mask(mask_slot, id.x, id.y);
    var c = c0;
    let strength = bitcast<f32>(job[5]);
    if (c0.a > 1e-6 && op > 0.0 && mk > 0.0 && strength > 1e-6) {
        let edge_sharpen = bitcast<f32>(job[6]);
        let cos = bitcast<f32>(job[7]);
        let sin = bitcast<f32>(job[8]);
        let corner_boost = bitcast<f32>(job[9]);
        let dynamic_blur = bitcast<f32>(job[10]);
        let base_offset = max(strength / 100.0 * 48.0, 0.25);
        let cw = max(i32(job[3]), 1);
        let ch = max(i32(job[4]), 1);
        let base_rgb = chroma_fast_sample(kx, ky, side, half, table, gx, gy);
        let center_luma = base_rgb.r * 0.299 + base_rgb.g * 0.587 + base_rgb.b * 0.114;
        var edge_mask = 0.0;
        if (edge_sharpen > 1e-6) {
            let l = chroma_fast_sample(kx, ky, side, half, table, gx - 1, gy);
            let r = chroma_fast_sample(kx, ky, side, half, table, gx + 1, gy);
            let u = chroma_fast_sample(kx, ky, side, half, table, gx, gy - 1);
            let d = chroma_fast_sample(kx, ky, side, half, table, gx, gy + 1);
            let gx_l = abs((r.r * 0.299 + r.g * 0.587 + r.b * 0.114) - (l.r * 0.299 + l.g * 0.587 + l.b * 0.114));
            let gy_l = abs((d.r * 0.299 + d.g * 0.587 + d.b * 0.114) - (u.r * 0.299 + u.g * 0.587 + u.b * 0.114));
            edge_mask = clamp((gx_l + gy_l) * 1.75, 0.0, 1.0);
        }
        let edge_distance = min(min(gx, gy), min(max(cw - 1 - gx, 0), max(ch - 1 - gy, 0)));
        let edge_t = 1.0 - clamp(f32(edge_distance) / (f32(min(cw, ch)) * 0.5), 0.0, 1.0);
        let edge_norm = edge_t * edge_t * (3.0 - 2.0 * edge_t);
        let offset_scale = 1.0 + edge_mask * edge_sharpen * 1.5 + edge_norm * corner_boost * 5.25;
        let dxi = i32(round(cos * base_offset * offset_scale));
        let dyi = i32(round(sin * base_offset * offset_scale));
        let rx = gx + dxi;
        let ry = gy + dyi;
        let bx = gx - dxi;
        let by = gy - dyi;
        let highlight0 = clamp((center_luma - 0.55) / 0.45, 0.0, 1.0);
        let highlight = highlight0 * highlight0 * (3.0 - 2.0 * highlight0);
        let blur_radius = base_offset * dynamic_blur * (0.35 + highlight * 1.85);
        var rgb = vec3<f32>(0.0);
        if (blur_radius <= 0.45) {
            rgb = vec3<f32>(
                chroma_fast_sample(kx, ky, side, half, table, rx, ry).r,
                base_rgb.g,
                chroma_fast_sample(kx, ky, side, half, table, bx, by).b,
            );
        } else {
            let bdx = i32(round(cos * blur_radius));
            let bdy = i32(round(sin * blur_radius));
            let r = chroma_fast_tap(kx, ky, side, half, table, rx, ry, bdx, bdy, 0u);
            let b = chroma_fast_tap(kx, ky, side, half, table, bx, by, bdx, bdy, 2u);
            let g_blur = chroma_fast_tap(kx, ky, side, half, table, gx, gy, bdx, bdy, 1u);
            let mixv = clamp(dynamic_blur * (0.15 + highlight * 0.4), 0.0, 1.0);
            rgb = vec3<f32>(r, base_rgb.g + (g_blur - base_rgb.g) * mixv, b);
        }
        let adj = vec4<f32>(rgb * c0.a, c0.a);
        c = finish_adjust(c0, adj, mode, op, mk);
    }
    if (p.isolate != 0u && p.bg.a > 0.0) {
        c = vec4<f32>(c.rgb + p.bg.rgb * (1.0 - c.a), 1.0);
    }
    let a = floor(clamp(c.a, 0.0, 1.0) * 32768.0 + 0.5);
    var r = 0.0;
    var g = 0.0;
    var b = 0.0;
    var a8 = 0u;
    if (a > 0.0) {
        let q = min(floor(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * 32768.0 + vec3<f32>(0.5)), vec3<f32>(a));
        let o = vec3<f32>(floor((q * 255.0 + vec3<f32>(floor(a / 2.0))) / a));
        r = o.r;
        g = o.g;
        b = o.b;
        a8 = u32(floor((a * 255.0 + 16384.0) / 32768.0));
    }
    if (a8 > 0u && p.pad1 != 0u) {
        let rgb = paper_apply_rgb(vec3<f32>(r, g, b) * (1.0 / 255.0), f32(gx) + 0.5, f32(gy) + 0.5);
        let o = min(vec3<u32>(floor(rgb * 255.0 + vec3<f32>(0.5))), vec3<u32>(255u));
        r = f32(o.r);
        g = f32(o.g);
        b = f32(o.b);
    }
    if ((p.flags & 1u) != 0u) {
        let odd = (((gx >> 4) + (gy >> 4)) & 1) != 0;
        let bg = select(p.chk0, p.chk1, odd);
        let bg8 = floor(bg.rgb * 255.0 + vec3<f32>(0.5));
        let af = f32(a8) * (1.0 / 255.0);
        let inv = 1.0 - af;
        r = floor(r * af + bg8.r * inv + 0.5);
        g = floor(g * af + bg8.g * inv + 0.5);
        b = floor(b * af + bg8.b * inv + 0.5);
        a8 = 255u;
    }
    let px = u32(r) | (u32(g) << 8u) | (u32(b) << 16u) | (a8 << 24u);
    chain_out_arr[z * 4096u + id.y * 64u + id.x] = px;
}
@fragment
fn fs_chain_blit(in: VOut) -> @location(0) vec4<f32> {
    let cs = 64u >> in.level;
    let lx = min(u32(floor(in.local.x)), cs - 1u);
    let ly = min(u32(floor(in.local.y)), cs - 1u);
    let k = 1u << in.level;
    let base = in.range.x * 4096u;
    var acc = vec4<u32>(0u);
    if (k == 1u) {
        let px = chain_src[base + ly * 64u + lx];
        acc = vec4<u32>(px & 255u, (px >> 8u) & 255u, (px >> 16u) & 255u, (px >> 24u) & 255u);
    } else {
        for (var yy = 0u; yy < k; yy++) {
            for (var xx = 0u; xx < k; xx++) {
                let px = chain_src[base + (ly * k + yy) * 64u + (lx * k + xx)];
                acc += vec4<u32>(px & 255u, (px >> 8u) & 255u, (px >> 16u) & 255u, (px >> 24u) & 255u);
            }
        }
        let d = k * k;
        acc = acc / vec4<u32>(d);
    }
    return vec4<f32>(f32(acc.r) / 255.0, f32(acc.g) / 255.0, f32(acc.b) / 255.0, f32(acc.a) / 255.0);
}
"#;

const CHROMA_COPY_SHADER: &str = r#"
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> jobs: array<u32>;
@compute @workgroup_size(8, 8, 1)
fn chroma_cache_copy(@builtin(global_invocation_id) id: vec3<u32>) {
    let n = jobs[0];
    if (id.z >= n || id.x >= 64u || id.y >= 64u) { return; }
    let slot = jobs[1u + id.z];
    dst[slot * 4096u + id.y * 64u + id.x] = src[id.z * 4096u + id.y * 64u + id.x];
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

pub(crate) struct Atlas {
    pub(crate) texture: wgpu::Texture,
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
    entries: Vec<[u32; 8]>,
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
    details_luma_pipeline: wgpu::ComputePipeline,
    details_field_pipeline: wgpu::ComputePipeline,
    chain_layout: wgpu::BindGroupLayout,
    chain_fill_pipeline: wgpu::ComputePipeline,
    chain_apply_pipeline: wgpu::ComputePipeline,
    chain_out_pipeline: wgpu::ComputePipeline,
    chain_blit_layout: wgpu::BindGroupLayout,
    chain_blit_pipeline: wgpu::RenderPipeline,
    chroma_fast_pipeline: wgpu::ComputePipeline,
    chroma_copy_pipeline: wgpu::ComputePipeline,
    chroma_cache_buf: Option<wgpu::Buffer>,
    chroma_cache_cap: u32,
    /// Плотная сетка «ключ плитки → слот f32-кэша» (u32::MAX — нет записи).
    chroma_grid: Vec<u32>,
    chroma_grid_w: i32,
    chroma_grid_h: i32,
    chroma_slot_last: Vec<u64>,
    chroma_slot_key: Vec<Key>,
    chroma_cache_free: Vec<u32>,
    chroma_cache_frame: u64,
    chroma_cache_sig: u64,
    /// Переиспользуемый буфер таблиц быстрого пути «色散».
    chroma_job_data: Vec<u32>,
    chroma_job_buf: Option<wgpu::Buffer>,
    chroma_copy_job_buf: Option<wgpu::Buffer>,
    chroma_dummy_slots_buf: Option<wgpu::Buffer>,
    chain_a_buf: Option<wgpu::Buffer>,
    chain_b_buf: Option<wgpu::Buffer>,
    chain_out_buf: Option<wgpu::Buffer>,
    blit_inst_buf: Option<wgpu::Buffer>,
    chain_job_buf: Option<wgpu::Buffer>,
    chain_slots_buf: Option<wgpu::Buffer>,
    chain_stage_buf: Option<wgpu::Buffer>,
    chain_taps_buf: Option<wgpu::Buffer>,
    atlas: Option<Arc<Atlas>>,
    pages: u32,
    /// (uid слоя, ключ плитки) → место в атласе.
    slots: HashMap<(u64, Key), Slot>,
    free: Vec<u32>,
    used: HashSet<u32>,
    frame: u64,
    lut_buf: Option<wgpu::Buffer>,
    lut_keys: Vec<(i32, i32)>,
    curve_buf: Option<wgpu::Buffer>,
    curve_keys: Vec<Arc<paint_core::curves::CurveLuts>>,
    params: [u8; 96],
    pending: Option<Pending>,
    entry_buf: Option<wgpu::Buffer>,
    inst_buf: Option<wgpu::Buffer>,
    upload_buf: Option<wgpu::Buffer>,
    upload_staging: Vec<u8>,
    upload_origins: Vec<wgpu::Origin3d>,
    /// (uid, key, slot) для каждой записи `upload_staging`/`upload_origins` — нужно,
    /// чтобы при отмене кадра убрать и привязку ключа к ещё не записанному слоту.
    upload_keys: Vec<(u64, Key, u32)>,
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
    /// Операции стопки под первой пространственной коррекцией:
    /// [kind, a, mode, opacity_bits, mask_res, 0, 0, 0]; kind 1 — CMYK, 2 — «сетка»,
    /// 3 — слой (a — порядковый номер слоя, mask_res — ресурс маски или MAX),
    /// 4 — кривые, 5 — яркость/контраст, 6 — точечная коррекция.
    below_ops: Vec<[u32; 8]>,
    below_resources: usize,
    la_active: bool,
    la_thickness: f32,
    la_param_base: u32,
    la_keys: Vec<Key>,
    /// Для каждого ключа LineArt — 9 соседних слотов атласа на каждый слой под линиями.
    la_slots: Vec<Vec<u32>>,
    details_active: bool,
    details_pad: i32,
    details_canvas: (i32, i32),
    details_param_base: u32,
    details_keys: Vec<Key>,
    details_slots: Vec<Vec<u32>>,
    details_luma_buf: Option<wgpu::Buffer>,
    details_job_buf: Option<wgpu::Buffer>,
    paper_buf: Option<wgpu::Buffer>,
    paper_lut_buf: Option<wgpu::Buffer>,
    paper_key: Option<paint_core::canvas_paper::CanvasPaperGpuKey>,
    paper_meta: Vec<u8>,
    paper_lut: Vec<u8>,
    paper_active: bool,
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
        st.chroma_cache_reset();
    }
}

impl GpuState {
    fn chroma_cache_reset(&mut self) {
        let cap = if self.chroma_cache_buf.is_some() { self.chroma_cache_cap } else { 0 };
        if self.chroma_grid.len() != (self.chroma_grid_w.max(0) as usize) * (self.chroma_grid_h.max(0) as usize) {
            self.chroma_grid = vec![u32::MAX; (self.chroma_grid_w.max(0) as usize) * (self.chroma_grid_h.max(0) as usize)];
        } else {
            self.chroma_grid.fill(u32::MAX);
        }
        self.chroma_slot_last.clear();
        self.chroma_slot_last.resize(cap as usize, 0);
        self.chroma_slot_key.clear();
        self.chroma_slot_key.resize(cap as usize, (i32::MIN, i32::MIN));
        self.chroma_cache_free = (0..cap).rev().collect();
        self.chroma_cache_sig = 0;
    }
}

/// Сбросить f32-кэш нижней части стопки выделенного пути «色散».
pub(crate) fn chroma_cache_clear() {
    let mut g = state_cell().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(st) = g.as_mut() {
        st.chroma_cache_reset();
    }
}


const TAG_CMYK: u32 = u32::MAX - 2;
const TAG_HALFTONE: u32 = u32::MAX - 3;
const TAG_LINEART: u32 = u32::MAX - 4;
const TAG_DETAILS: u32 = u32::MAX - 5;
const TAG_NOOP: u32 = u32::MAX - 6;
const TAG_POINT: u32 = u32::MAX - 7;

pub(crate) fn op_adj<'a>(op: &GpuOp<'a>) -> Option<GpuAdj<'a>> {
    match op {
        GpuOp::Layer(l, mode, opacity) => Some(GpuAdj {
            uid: l.uid,
            opacity: *opacity,
            mode: *mode,
            mask: l.mask.as_ref().map(|m| &m.hide),
        }),
        GpuOp::Brightness { adj, .. }
        | GpuOp::Curves { adj, .. }
        | GpuOp::Cmyk(_, adj)
        | GpuOp::Halftone(_, adj)
        | GpuOp::LineArt(_, adj)
        | GpuOp::Details(_, adj)
        | GpuOp::Chroma { adj, .. }
        | GpuOp::Point { adj, .. } => Some(*adj),
        GpuOp::ClipGroup { .. } => None,
    }
}

/// Сколько слотов-ресурсов атласа нужно стопке: слои с пикселями плюс по одному ресурсу
/// на каждую маску (слоя или коррекции).
pub(crate) fn atlas_resources(stack: &[GpuOp<'_>]) -> usize {
    stack.iter().map(|op| match op {
        GpuOp::Layer(l, ..) => 1 + usize::from(l.mask.is_some()) + usize::from(paint_core::effects::fringe_reach(l) > 0),
        GpuOp::ClipGroup { base, clips, .. } => {
            1 + usize::from(base.mask.is_some()) + usize::from(paint_core::effects::fringe_reach(base) > 0)
                + clips.iter().map(|c| 1 + usize::from(c.layer.mask.is_some()) + usize::from(paint_core::effects::fringe_reach(c.layer) > 0)).sum::<usize>()
        }
        _ => usize::from(op_adj(op).is_some_and(|a| a.mask.is_some())),
    }).sum::<usize>().max(1)
}

pub(crate) fn spatial_margin(stack: &[GpuOp<'_>], canvas: (i32, i32)) -> i32 {
    stack.iter().map(|op| match op {
        GpuOp::Details(d, _) => d.reach(canvas).max(0),
        GpuOp::LineArt(..) => paint_core::document::GPU_LINEART_MARGIN,
        GpuOp::Chroma { ca, .. } => ca.reach().max(0),
        GpuOp::Layer(l, ..) => paint_core::effects::fringe_reach(l),
        GpuOp::ClipGroup { base, clips, .. } => paint_core::effects::fringe_reach(base)
            .max(clips.iter().map(|c| paint_core::effects::fringe_reach(c.layer)).max().unwrap_or(0)),
        _ => 0,
    }).sum()
}

/// Стопка требует цепочечного GPU-прохода (несколько пространственных коррекций,
/// «色散» или большой запас выборки), а не однопроходного шейдера живого показа.
pub(crate) fn stack_needs_chain(stack: &[GpuOp<'_>], canvas: (i32, i32)) -> bool {
    let layer_fx = |l: &paint_core::layer::Layer| {
        matches!(l.effect.as_ref(), Some(paint_core::effects::Effect::Binary { .. }))
            || paint_core::effects::fringe_reach(l) > 0
            || l.styles.as_deref().and_then(|s| s.overlay).is_some_and(|o| o.opacity > 0)
    };
    stack.iter().any(|op| match op {
        GpuOp::Chroma { .. } => true,
        GpuOp::ClipGroup { .. } => true,
        GpuOp::Layer(l, ..) => layer_fx(l),
        _ => false,
    })
        || stack.iter().filter(|op| matches!(op, GpuOp::Details(..) | GpuOp::Chroma { .. } | GpuOp::LineArt(..))).count() > 1
        || spatial_margin(stack, canvas) > TILE as i32
}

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
    // Четвёртый vec4 — метаданные ядра для цепочки: (taps_off, taps_count, weight, 0).
    out.extend_from_slice(&[0.0; 4]);
}

fn push_details_fx(out: &mut Vec<f32>, d: &Details, canvas: (i32, i32)) {
    let sharpness = d.sharpness.clamp(-100.0, 100.0) / 100.0;
    let clarity = d.clarity.clamp(-100.0, 100.0) / 100.0;
    let dehaze = d.dehaze.clamp(-100.0, 100.0) / 100.0;
    let structure = d.structure.clamp(-100.0, 100.0) / 100.0;
    let center = d.center.clamp(-100.0, 100.0) / 100.0;
    let emboss = d.emboss.clamp(-100.0, 100.0) / 100.0;
    let (cr, sr) = paint_core::adjust::details_radii(canvas);
    let fc = paint_core::adjust::details_far_radius(cr);
    let fs = paint_core::adjust::details_far_radius(sr);
    out.extend_from_slice(&[sharpness, clarity, dehaze, structure]);
    out.extend_from_slice(&[center, canvas.0.max(1) as f32, canvas.1.max(1) as f32, cr as f32]);
    out.extend_from_slice(&[sr as f32, fc as f32, fs as f32, emboss]);
}

fn push_chroma_fx(out: &mut Vec<f32>, ca: &paint_core::adjust::ChromaticAberration) {
    let strength = ca.strength.clamp(0.0, 100.0);
    let edge = ca.edge_sharpen.clamp(0.0, 100.0) / 100.0;
    let angle = ca.angle * std::f32::consts::PI / 180.0;
    let (sin, cos) = angle.sin_cos();
    let corner = ca.corner_boost.clamp(0.0, 500.0) / 500.0;
    let blur = ca.dynamic_blur.clamp(0.0, 100.0) / 100.0;
    out.extend_from_slice(&[strength, edge, cos, sin]);
    out.extend_from_slice(&[corner, blur, 0.0, 0.0]);
}

fn point_fx_len(a: &Adjust) -> u32 {
    match a {
        Adjust::Levels(_) | Adjust::HueSaturation(_) => 2,
        Adjust::GradientMap(stops) => 1 + stops.len() as u32,
        Adjust::ColorBalance(_) => 4,
        _ => 1,
    }
}

fn push_point_fx(out: &mut Vec<f32>, a: &Adjust) {
    match a {
        Adjust::Levels(l) => {
            let ib = l.in_black as f32 / 255.0;
            let iw = l.in_white.max(l.in_black.saturating_add(1)) as f32 / 255.0;
            let gamma = l.gamma.clamp(0.1, 10.0) as f32;
            out.extend_from_slice(&[1.0, ib, iw, gamma]);
            out.extend_from_slice(&[l.out_black as f32 / 255.0, l.out_white as f32 / 255.0, 0.0, 0.0]);
        }
        Adjust::HueSaturation(h) => {
            out.extend_from_slice(&[2.0, h.hue as f32 / 60.0, h.saturation as f32 / 100.0, h.luminance as f32 / 100.0]);
            out.extend_from_slice(&[if h.colorize { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0]);
        }
        Adjust::GradientMap(stops) => {
            let n = stops.len() as u32;
            out.extend_from_slice(&[3.0, n as f32, 0.0, 0.0]);
            for s in stops.iter() {
                out.extend_from_slice(&[
                    s.at.clamp(0.0, 1.0),
                    s.color[0] as f32 / 255.0,
                    s.color[1] as f32 / 255.0,
                    s.color[2] as f32 / 255.0,
                ]);
            }
        }
        Adjust::Invert => out.extend_from_slice(&[4.0, 0.0, 0.0, 0.0]),
        Adjust::Posterize(n) => out.extend_from_slice(&[5.0, (*n).clamp(2, 64) as f32 - 1.0, 0.0, 0.0]),
        Adjust::Threshold(t) => out.extend_from_slice(&[6.0, *t as f32, 0.0, 0.0]),
        Adjust::BrightnessContrast(bc) => out.extend_from_slice(&[
            7.0,
            bc.brightness as f32 / 100.0,
            bc.contrast as f32 / 100.0,
            bc.depth as f32 / 100.0,
        ]),
        Adjust::ColorBalance(cb) => {
            out.extend_from_slice(&[8.0, if cb.preserve_luminosity { 1.0 } else { 0.0 }, 0.0, 0.0]);
            for z in [cb.shadows, cb.midtones, cb.highlights] {
                out.extend_from_slice(&[z.cyan_red as f32, z.magenta_green as f32, z.yellow_blue as f32, 0.0]);
            }
        }
        _ => out.extend_from_slice(&[0.0, 0.0, 0.0, 0.0]),
    }
}

pub(crate) fn param_base_of(stack: &[GpuOp<'_>], upto: usize) -> u32 {
    let mut n = 0u32;
    for op in &stack[..upto] {
        n += match op {
            GpuOp::Cmyk(..) => 4,
            GpuOp::Halftone(..) => 9,
            GpuOp::LineArt(..) => 4,
            GpuOp::Details(..) => 3,
            GpuOp::Brightness { .. } => 2,
            GpuOp::Point { adjust, .. } => point_fx_len(adjust),
            _ => 0,
        };
    }
    n
}

/// Коэффициенты быстрого 15-битного пути Brightness/Contrast для одного слоя:
/// `[a, b, kk, c]` (vec4) и `[positive, 0, 0, 0]` (vec4).
fn bc_coeff(brightness: i32, contrast: i32) -> [f32; 8] {
    let b = brightness as f64 * 0.01;
    let bb = b * b;
    let k = contrast as f64 * 0.01;
    let kk = if k >= 0.0 { k * k * 4.0 + 1.0 } else { k + 1.0 };
    let a = 1.0 + bb;
    let bcoef = if b >= 0.0 { bb } else { -2.0 * bb };
    let ccoef = 0.5 * (1.0 - kk);
    [a as f32, bcoef as f32, kk as f32, ccoef as f32, if b >= 0.0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0]
}

fn push_bc_fx(out: &mut Vec<f32>, brightness: i32, contrast: i32) {
    out.extend_from_slice(&bc_coeff(brightness, contrast));
}

/// Номер слота Curves/Brightness в общем буфере (порядок соответствующих операций в стеке).
pub(crate) fn curves_slot_of(stack: &[GpuOp<'_>], upto: usize) -> u32 {
    stack[..upto].iter().filter(|op| matches!(op, GpuOp::Curves { .. })).count() as u32
}
pub(crate) fn bc_slot_of(stack: &[GpuOp<'_>], upto: usize) -> u32 {
    stack[..upto].iter().filter(|op| matches!(op, GpuOp::Brightness { .. })).count() as u32
}
impl GpuState {
    fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        renderer: Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>>,
    ) -> Option<Self> {
        let limits = device.limits();
        // gpu_live_chain 的计算布局需要 11 个 storage buffer（绑定 3/4/5/7/9/10/12/13/15/17/18）。
        // wgpu 创建绑定组布局时超出设备上限会直接 panic，所以在建状态前先拒绝，由上层回落。
        if limits.max_texture_dimension_2d < 4096 || limits.max_texture_array_layers < 1 || limits.max_storage_buffers_per_shader_stage < 11 {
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
                entry(12, storage(true)),
                entry(13, storage(true)),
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
                centry(2, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                centry(3, storage(true)),
                centry(4, storage(true)),
                centry(5, storage(true)),
                centry(7, storage(false)),
                centry(8, storage(false)),
                centry(9, storage(true)),
                centry(10, storage(true)),
                centry(11, storage(false)),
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
        });
        let details_luma_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_details_luma"),
            layout: Some(&compute_pl),
            module: &module,
            entry_point: "build_details_luma",
            compilation_options: Default::default(),
            cache: None,
        });
        let details_field_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_details_field"),
            layout: Some(&compute_pl),
            module: &module,
            entry_point: "compute_details_field",
            compilation_options: Default::default(),
            cache: None,
        });
        let chain_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_live_chain"),
            entries: &[
                centry(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Uint, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false }),
                centry(2, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                centry(3, storage(true)),
                centry(4, storage(true)),
                centry(5, storage(true)),
                centry(7, storage(false)),
                centry(9, storage(true)),
                centry(10, storage(true)),
                centry(12, storage(true)),
                centry(13, storage(true)),
                centry(15, storage(false)),
                centry(17, storage(true)),
                centry(18, storage(false)),
                wgpu::BindGroupLayoutEntry {
                    binding: 19,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });
        let chain_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_live_chain"),
            bind_group_layouts: &[&chain_layout],
            push_constant_ranges: &[],
        });
        let chain_fill_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_chain_fill"),
            layout: Some(&chain_pl),
            module: &module,
            entry_point: "chain_fill",
            compilation_options: Default::default(),
            cache: None,
        });
        let chain_apply_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_chain_apply"),
            layout: Some(&chain_pl),
            module: &module,
            entry_point: "chain_apply",
            compilation_options: Default::default(),
            cache: None,
        });
        let chain_out_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_chain_out"),
            layout: Some(&chain_pl),
            module: &module,
            entry_point: "chain_out",
            compilation_options: Default::default(),
            cache: None,
        });
        let chain_blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_live_chain_blit"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 20,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: storage(true),
                count: None,
            }],
        });
        let chain_blit_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_live_chain_blit"),
            bind_group_layouts: &[&chain_blit_layout],
            push_constant_ranges: &[],
        });
        let chain_blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gpu_live_chain_blit"),
            layout: Some(&chain_blit_pl),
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
                entry_point: "fs_chain_blit",
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview: None,
            cache: None,
        });
        let chroma_fast_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_chroma_fast"),
            layout: Some(&chain_pl),
            module: &module,
            entry_point: "chroma_fast_main",
            compilation_options: Default::default(),
            cache: None,
        });
        let chroma_copy_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_live_chroma_cache_copy"),
            source: wgpu::ShaderSource::Wgsl(CHROMA_COPY_SHADER.into()),
        });
        let chroma_copy_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_live_chroma_cache_copy"),
            entries: &[
                centry(0, storage(true)),
                centry(1, storage(false)),
                centry(2, storage(true)),
            ],
        });
        let chroma_copy_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_live_chroma_cache_copy"),
            bind_group_layouts: &[&chroma_copy_layout],
            push_constant_ranges: &[],
        });
        let chroma_copy_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_live_chroma_cache_copy"),
            layout: Some(&chroma_copy_pl),
            module: &chroma_copy_module,
            entry_point: "chroma_cache_copy",
            compilation_options: Default::default(),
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
            compute_layout,
            build_pipeline,
            field_pipeline,
            details_luma_pipeline,
            details_field_pipeline,
            chain_layout,
            chain_fill_pipeline,
            chain_apply_pipeline,
            chain_out_pipeline,
            chain_blit_layout,
            chain_blit_pipeline,
            chroma_fast_pipeline,
            chroma_copy_pipeline,
            chroma_cache_buf: None,
            chroma_cache_cap: 0,
            chroma_grid: Vec::new(),
            chroma_grid_w: 0,
            chroma_grid_h: 0,
            chroma_slot_last: Vec::new(),
            chroma_slot_key: Vec::new(),
            chroma_cache_free: Vec::new(),
            chroma_cache_frame: 0,
            chroma_cache_sig: 0,
            chroma_job_data: Vec::new(),
            chroma_job_buf: None,
            chroma_copy_job_buf: None,
            chroma_dummy_slots_buf: None,
            chain_a_buf: None,
            chain_b_buf: None,
            chain_out_buf: None,
            blit_inst_buf: None,
            chain_job_buf: None,
            chain_slots_buf: None,
            chain_stage_buf: None,
            chain_taps_buf: None,
            atlas: None,
            pages: 0,
            slots: HashMap::new(),
            free: Vec::new(),
            used: HashSet::new(),
            frame: 0,
            lut_buf: Some(lut_buf),
            lut_keys: Vec::new(),
            curve_buf: Some(curve_buf),
            curve_keys: Vec::new(),
            params: [0; 96],
            pending: None,
            entry_buf: None,
            inst_buf: None,
            upload_buf: None,
            upload_staging: Vec::new(),
            upload_origins: Vec::new(),
            upload_keys: Vec::new(),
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
            below_resources: 0,
            la_active: false,
            la_thickness: 13.0,
            la_param_base: 0,
            la_keys: Vec::new(),
            la_slots: Vec::new(),
            details_active: false,
            details_pad: 10,
            details_canvas: (1, 1),
            details_param_base: 0,
            details_keys: Vec::new(),
            details_slots: Vec::new(),
            details_luma_buf: None,
            details_job_buf: None,
            paper_buf: None,
            paper_lut_buf: None,
            paper_key: None,
            paper_meta: Vec::new(),
            paper_lut: Vec::new(),
            paper_active: false,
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
        self.atlas = Some(Arc::new(Atlas { texture, view }));
        self.pages = pages;
        // Старые слоты в новом атласе недействительны: их отложенные копии тоже
        // нельзя доигрывать, иначе они перезапишут чужие новые слоты.
        self.upload_staging.clear();
        self.upload_origins.clear();
        self.upload_keys.clear();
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
        if let Some(s) = self.slots.get_mut(&(uid, key)) {
            s.last = self.frame;
            self.used.insert(s.slot);
            return Some(s.slot);
        }
        let tile = tile?;
        let slot = self.alloc_slot()?;
        self.write_slot(slot, &tile.0);
        self.slots.insert((uid, key), Slot { slot, last: self.frame });
        self.used.insert(slot);
        Some(slot)
    }

    /// Поднять плитку маски слоя/коррекции в атлас (пакуем hide 0..16384 в R-канал).
    /// `u32::MAX` — плитки нет (маска в этом месте полностью открыта).
    pub(crate) fn ensure_mask(&mut self, uid: u64, key: Key, mask: Option<&paint_core::tile::MaskMap>) -> u32 {
        const MASK_BIT: u64 = 1u64 << 63;
        let mkey = (uid ^ MASK_BIT, key);
        if let Some(s) = self.slots.get_mut(&mkey) {
            s.last = self.frame;
            self.used.insert(s.slot);
            return s.slot;
        }
        let Some(t) = mask.and_then(|m| m.tiles.get(&key)) else { return u32::MAX; };
        let Some(slot) = self.alloc_slot() else { return u32::MAX; };
        let mut px = vec![[0u16; 4]; 64 * 64];
        for (dst, &m) in px.iter_mut().zip(t.0.iter()) {
            *dst = [m, m, m, m];
        }
        self.write_slot(slot, &px);
        self.slots.insert(mkey, Slot { slot, last: self.frame });
        self.used.insert(slot);
        slot
    }

    /// Обновить плитку активного слоя (всегда перезаписать — она изменилась мазком).
    /// Байты копятся в общей площадке и уходят в атлас одной записью в `prepare`:
    /// на кисти 1000 px это сотни плиток за кадр, поштучные `write_texture` стоили ~1.3 мс.
    pub(crate) fn force_tile(&mut self, uid: u64, key: Key, tile: Option<&paint_core::tile::Tile<[u16; 4]>>) {
        match tile {
            Some(t) => {
                if t.0.len() != 64 * 64 || self.atlas.is_none() {
                    return;
                }
                let slot = match self.slots.get(&(uid, key)) {
                    Some(s) => s.slot,
                    None => match self.alloc_slot() {
                        Some(s) => s,
                        None => return,
                    },
                };
                let origin = wgpu::Origin3d { x: (slot % 64) * 64, y: ((slot / 64) % 64) * 64, z: slot / PER_PAGE };
                // SAFETY: [u16; 4] без промежутков.
                let bytes = unsafe { std::slice::from_raw_parts(t.0.as_ptr() as *const u8, t.0.len() * 8) };
                self.upload_staging.extend_from_slice(bytes);
                self.upload_origins.push(origin);
                self.upload_keys.push((uid, key, slot));
                self.slots.insert((uid, key), Slot { slot, last: self.frame });
                self.used.insert(slot);
                let rkey = (raw_layer_uid(uid), key);
                if let Some(rs) = self.slots.get(&rkey) {
                    let rslot = rs.slot;
                    self.write_slot(rslot, &t.0);
                    if let Some(rsm) = self.slots.get_mut(&rkey) {
                        rsm.last = self.frame;
                    }
                    self.used.insert(rslot);
                }
            }
            None => {
                if let Some(s) = self.slots.remove(&(uid, key)) {
                    self.free.push(s.slot);
                    self.used.remove(&s.slot);
                }
                let rkey = (raw_layer_uid(uid), key);
                if let Some(s) = self.slots.remove(&rkey) {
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

    pub(crate) fn set_params(
        &mut self,
        bg: [f32; 4],
        stack: &GpuStack<'_>,
        isolate: bool,
        canvas: (i32, i32),
        paper: Option<&paint_core::canvas_paper::CanvasPaperFx>,
        post: (u32, [f32; 4], [f32; 4]),
    ) {
        if let Some(fx) = paper {
            self.paper_active = true;
            let key = fx.gpu_key();
            if self.paper_key != Some(key) {
                let data = fx.gpu_pack();
                self.paper_meta = data.meta.iter().flat_map(|v| v.to_le_bytes()).collect();
                self.paper_lut = data.lut.iter().flat_map(|v| v.to_le_bytes()).collect();
                self.paper_key = Some(key);
            }
        } else {
            self.paper_active = false;
        }
        let curve_list: Vec<Arc<paint_core::curves::CurveLuts>> = stack.iter().filter_map(|op| match op {
            GpuOp::Curves { luts, .. } => Some(luts.clone()),
            _ => None,
        }).collect();
        let curve_same = self.curve_keys.len() == curve_list.len()
            && self.curve_keys.iter().zip(curve_list.iter()).all(|(a, b)| Arc::ptr_eq(a, b));
        if !curve_same {
            let total: usize = curve_list.iter().map(|l| l.lut.len()).sum();
            if total > 0 {
                let mut bytes = Vec::with_capacity(total * 4);
                for luts in &curve_list {
                    for q in luts.lut.iter() {
                        bytes.extend_from_slice(&(*q as u32).to_le_bytes());
                    }
                }
                {
                    let buf = Self::ensure_buf(&self.device, &mut self.curve_buf, bytes.len() as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_curves");
                    self.queue.write_buffer(buf, 0, &bytes);
                }
            }
            self.curve_keys = curve_list;
        }
        let bc_list: Vec<(i32, i32)> = stack.iter().filter_map(|op| match op {
            GpuOp::Brightness { brightness, contrast, .. } => Some((*brightness, *contrast)),
            _ => None,
        }).collect();
        if self.lut_keys != bc_list {
            if !bc_list.is_empty() {
                let mut bytes = Vec::with_capacity(bc_list.len() * 32769 * 4);
                for &(brightness, contrast) in &bc_list {
                    let lut = paint_core::document::brightness_lut(brightness, contrast);
                    for q in lut.iter() {
                        bytes.extend_from_slice(&(*q as u32).to_le_bytes());
                    }
                }
                {
                    let buf = Self::ensure_buf(&self.device, &mut self.lut_buf, bytes.len() as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_lut");
                    self.queue.write_buffer(buf, 0, &bytes);
                }
            }
            self.lut_keys = bc_list;
        }
        let first_bc = stack.iter().find_map(|op| match op {
            GpuOp::Brightness { brightness, contrast, .. } => Some(bc_coeff(*brightness, *contrast)),
            _ => None,
        });
        let (positive, ca, cb, ckk, cc) = if let Some(c) = first_bc {
            ((c[4] as u32), c[0], c[1], c[2], c[3])
        } else {
            (0, 0.0, 0.0, 1.0, 0.0)
        };
        let chain_mode = stack_needs_chain(stack, canvas);
        let la_pos = if chain_mode { None } else { stack.iter().position(|op| matches!(op, GpuOp::LineArt(..) | GpuOp::Details(..))) };
        let n_layers_below = la_pos.map(|p| stack[..p].iter().filter(|op| matches!(op, GpuOp::Layer(..))).count()).unwrap_or(0) as u32;
        let mut mask_res_next = n_layers_below;
        let mut fx: Vec<f32> = Vec::new();
        let mut below_ops: Vec<[u32; 8]> = Vec::new();
        let mut below_layer_ord = 0u32;
        let mut la_active = false;
        let mut la_thickness = 13.0f32;
        let mut la_param_base = 0u32;
        let mut details_active = false;
        let mut details_param_base = 0u32;
        let mut curve_slot = 0u32;
        let mut bc_slot = 0u32;
        let mut push_below = |kind: u32, a: u32, adj: GpuAdj<'_>, mask_next: &mut u32, below_ops: &mut Vec<[u32; 8]>, extra: u32| {
            let mr = if adj.mask.is_some() {
                let r = *mask_next;
                *mask_next += 1;
                r
            } else {
                u32::MAX
            };
            below_ops.push([kind, a, adj.mode, adj.opacity.to_bits(), mr, extra, 0, 0]);
        };
        for (i, op) in stack.iter().enumerate() {
            match op {
                GpuOp::Cmyk(c, adj) => {
                    let base = (fx.len() / 4) as u32;
                    let amt = |v: f32| (v / 100.0).clamp(-1.0, 1.0);
                    push_cmyk_fx(&mut fx, c.dot_size, c.angle, [amt(c.cyan), amt(c.magenta), amt(c.yellow), amt(c.black)]);
                    if la_pos.is_some_and(|p| i < p) {
                        push_below(1, base, *adj, &mut mask_res_next, &mut below_ops, 0);
                    }
                }
                GpuOp::Halftone(h, adj) => {
                    let base = (fx.len() / 4) as u32;
                    push_halftone_fx(&mut fx, h);
                    if la_pos.is_some_and(|p| i < p) {
                        push_below(2, base, *adj, &mut mask_res_next, &mut below_ops, 0);
                    }
                }
                GpuOp::LineArt(la, _) => {
                    la_active = true;
                    la_thickness = la.thickness;
                    la_param_base = (fx.len() / 4) as u32;
                    push_lineart_fx(&mut fx, la);
                }
                GpuOp::Details(d, _) => {
                    if !chain_mode {
                        details_active = true;
                        details_param_base = (fx.len() / 4) as u32;
                    }
                    push_details_fx(&mut fx, d, canvas);
                }
                GpuOp::Chroma { ca, .. } => {
                    push_chroma_fx(&mut fx, ca);
                }
                GpuOp::ClipGroup { .. } => {}
                GpuOp::Point { adjust, adj } => {
                    let base = (fx.len() / 4) as u32;
                    push_point_fx(&mut fx, adjust);
                    if la_pos.is_some_and(|p| i < p) {
                        push_below(6, base, *adj, &mut mask_res_next, &mut below_ops, 0);
                    }
                }
                GpuOp::Layer(l, mode, oper) => {
                    if la_pos.is_some_and(|p| i < p) {
                        let mr = if l.mask.is_some() {
                            let r = mask_res_next;
                            mask_res_next += 1;
                            r
                        } else {
                            u32::MAX
                        };
                        below_ops.push([3, below_layer_ord, *mode, oper.to_bits(), mr, 0, 0, 0]);
                        below_layer_ord += 1;
                    }
                }
                GpuOp::Curves { adj, .. } => {
                    let slot = curve_slot;
                    curve_slot += 1;
                    if la_pos.is_some_and(|p| i < p) {
                        push_below(4, slot, *adj, &mut mask_res_next, &mut below_ops, 0);
                    }
                }
                GpuOp::Brightness { brightness, contrast, adj } => {
                    let slot = bc_slot;
                    bc_slot += 1;
                    let coeff_base = (fx.len() / 4) as u32;
                    push_bc_fx(&mut fx, *brightness, *contrast);
                    if la_pos.is_some_and(|p| i < p) {
                        push_below(5, slot, *adj, &mut mask_res_next, &mut below_ops, coeff_base);
                    }
                }
            }
        }
        self.fx_bytes = fx.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.below_ops = below_ops;
        self.below_resources = if self.below_ops.is_empty() { 0 } else { mask_res_next as usize };
        self.la_active = la_active;
        self.la_thickness = la_thickness;
        self.la_param_base = la_param_base;
        self.details_active = details_active;
        self.details_param_base = details_param_base;
        self.details_canvas = (canvas.0.max(1), canvas.1.max(1));
        self.details_pad = paint_core::adjust::details_field_margin(self.details_canvas).clamp(0, TILE as i32);
        let has_print = stack.iter().any(|op| matches!(op, GpuOp::Cmyk(..) | GpuOp::Halftone(..) | GpuOp::LineArt(..)));
        let iso_code = if has_print { 2u32 } else if isolate { 1u32 } else { 0u32 };
        let mut params = Vec::with_capacity(96);
        for v in bg {
            params.extend_from_slice(&v.to_le_bytes());
        }
        for v in post.1 {
            params.extend_from_slice(&v.to_le_bytes());
        }
        for v in post.2 {
            params.extend_from_slice(&v.to_le_bytes());
        }
        for v in [ca, cb, ckk, cc] {
            params.extend_from_slice(&v.to_le_bytes());
        }
        params.extend_from_slice(&(1.0 / paint_core::pixel::ONE as f32).to_le_bytes());
        params.extend_from_slice(&self.pages.to_le_bytes());
        params.extend_from_slice(&iso_code.to_le_bytes());
        params.extend_from_slice(&positive.to_le_bytes());
        params.extend_from_slice(&(la_active as u32).to_le_bytes());
        params.extend_from_slice(&la_param_base.to_le_bytes());
        params.extend_from_slice(&(self.paper_active as u32).to_le_bytes());
        params.extend_from_slice(&post.0.to_le_bytes());
        if params.len() == 96 {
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

    /// Прогрев конвейера отрисовки плиток: первая сборка задания компилирует шейдер и
/// создаёт привязки (на Windows это заметные мс). Рисуем одну плитку в невидимую
/// временную текстуру, чтобы первый кадр мазка не подвисал.
    pub(crate) fn warmup(&mut self) {
        if self.atlas.is_none() {
            return;
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_live_warmup"),
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let render_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let target = Arc::new(GpuTileInner { texture, render_view });
        self.pending = Some(Pending {
            entries: vec![[0, 0, 1.0f32.to_bits(), 0, 0, 0, 0, 0]],
            instances: vec![instance(0, 1, 0, 0, 0)],
            passes: vec![PendingPass { target, start: 0, count: 1 }],
        });
        self.preview_copies.clear();
        self.la_keys.clear();
        self.la_slots.clear();
        self.details_keys.clear();
        self.details_slots.clear();
        let n_resources = self.below_resources;
        if n_resources > 0 {
            if self.la_active {
                // Полная пачка плиток для поля «линий»: прогревает вычислительные конвейеры
                // и заранее заказывает буферы того же размера, что и первый кадр мазка.
                self.la_keys.resize(LA_CHUNK, (0, 0));
                self.la_slots.resize(LA_CHUNK, vec![0u32; 9 * n_resources]);
            }
            if self.details_active {
                self.details_keys.resize(LA_CHUNK, (0, 0));
                self.details_slots.resize(LA_CHUNK, vec![0u32; 9 * n_resources]);
            }
        }
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_warmup") });
        self.prepare(&mut enc);
        self.queue.submit(Some(enc.finish()));
    }

    pub(crate) fn submit(&mut self, entries: Vec<[u32; 8]>, instances: Vec<[u32; 8]>, passes: Vec<(Arc<GpuTileInner>, usize, usize)>) -> bool {
        if passes.is_empty() {
            self.pending = None;
            self.preview_copies.clear();
            self.discard_staged_uploads();
            return false;
        }
        // Поле «Деталей» — 4 канала по 4096 f32 на плитку; одна привязка должна
        // помещаться в лимит адаптера, иначе wgpu вернёт ошибку валидации и плитки
        // останутся частично обновлёнными (битые квадраты). Лучше безопасно уйти
        // на CPU-догон, чем отдать повреждённый кадр.
        if self.details_active && !self.details_keys.is_empty() {
            let need = self.details_keys.len() as u64 * 4 * 4096 * 4;
            let lim = self.device.limits();
            if need > lim.max_storage_buffer_binding_size as u64 || need > lim.max_buffer_size as u64 {
                self.pending = None;
                self.preview_copies.clear();
                self.details_keys.clear();
                self.details_slots.clear();
                self.discard_staged_uploads();
                return false;
            }
        }
        self.pending = Some(Pending {
            entries,
            instances,
            passes: passes.into_iter().map(|(target, start, count)| PendingPass { target, start, count }).collect(),
        });
        true
    }

    /// Отменить ещё не скопированные в атлас плитки: убрать их привязки, чтобы
    /// слоты не остались с устаревшим содержимым и не были заняты дважды.
    fn discard_staged_uploads(&mut self) {
        for (uid, key, slot) in self.upload_keys.drain(..) {
            if let Some(s) = self.slots.get(&(uid, key)) {
                if s.slot == slot {
                    self.slots.remove(&(uid, key));
                    self.free.push(slot);
                    self.used.remove(&slot);
                }
            }
        }
        self.upload_staging.clear();
        self.upload_origins.clear();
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
            self.details_keys.clear();
            self.details_slots.clear();
            self.discard_staged_uploads();
            return;
        };
        let copies = std::mem::take(&mut self.preview_copies);
        let la_keys = std::mem::take(&mut self.la_keys);
        let la_slots = std::mem::take(&mut self.la_slots);
        let details_keys = std::mem::take(&mut self.details_keys);
        let details_slots = std::mem::take(&mut self.details_slots);
        let Some(atlas) = &self.atlas else { return };
        // Пачка обновлённых плиток слоёв: одна запись в площадку и копии в атлас.
        if !self.upload_origins.is_empty() {
            let total = self.upload_staging.len() as u64;
            let ub = Self::ensure_buf(&self.device, &mut self.upload_buf, total.max(64), wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST, "gpu_live_upload").clone();
            self.queue.write_buffer(&ub, 0, &self.upload_staging);
            for (i, origin) in self.upload_origins.drain(..).enumerate() {
                encoder.copy_buffer_to_texture(
                    wgpu::ImageCopyBuffer {
                        buffer: &ub,
                        layout: wgpu::ImageDataLayout { offset: i as u64 * 64 * 64 * 8, bytes_per_row: Some(64 * 8), rows_per_image: Some(64) },
                    },
                    wgpu::ImageCopyTexture { texture: &atlas.texture, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                    wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                );
            }
            self.upload_staging.clear();
            self.upload_origins.clear();
            self.upload_keys.clear();
        }
        if job.passes.is_empty() {
            return;
        }
        if !copies.is_empty() {
            let _ = crate::gpu_tip::copy_vram_views_to_atlas(&copies, &atlas.texture, encoder);
        }
        let cast6 = |v: &[[u32; 8]]| -> Vec<u8> { v.iter().flatten().flat_map(|x| x.to_le_bytes()).collect() };
        let cast8 = |v: &[[u32; 8]]| -> Vec<u8> { v.iter().flatten().flat_map(|x| x.to_le_bytes()).collect() };
        let entry_bytes = if job.entries.is_empty() { vec![0u8; 32] } else { cast6(&job.entries) };
        let inst_bytes = cast8(&job.instances);
        let eb = Self::ensure_buf(&self.device, &mut self.entry_buf, entry_bytes.len() as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_entries").clone();
        let ib = Self::ensure_buf(&self.device, &mut self.inst_buf, inst_bytes.len() as u64, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, "gpu_live_inst").clone();
        let ub = Self::ensure_buf(&self.device, &mut self.uniform_buf, 96, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, "gpu_live_params").clone();
        let fx_write = if self.fx_bytes.is_empty() { vec![0u8; 64] } else { self.fx_bytes.clone() };
        let pb = Self::ensure_buf(&self.device, &mut self.param_buf, fx_write.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_fx").clone();
        self.queue.write_buffer(&eb, 0, &entry_bytes);
        self.queue.write_buffer(&ib, 0, &inst_bytes);
        self.queue.write_buffer(&ub, 0, &self.params);
        self.queue.write_buffer(&pb, 0, &fx_write);
        let nk = if self.la_active { la_keys.len() } else { 0 };
        let nk_det = if self.details_active { details_keys.len() } else { 0 };
        if self.la_active {
            let key_bits = self.la_thickness.to_bits();
            if self.taps_key != Some(key_bits) {
                let (taps, weight) = paint_core::adjust::line_art_taps(self.la_thickness);
                let mut bytes = Vec::with_capacity(taps.len() * 16);
                for t in &taps {
                    // Четвёртая доля — линейное смещение соседа в общей памяти блока поля (28 px/строку).
                    let lin = t[1] * 28.0 + t[0];
                    for v in [t[0], t[1], t[2], lin] {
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
        let field_tiles = nk.max(nk_det.saturating_mul(4));
        let fsz = if field_tiles > 0 { (field_tiles * 4096 * 4) as u64 } else { 64 };
        // Привязка хранит буфер целиком, поэтому старый разросшийся буфер после
        // повышения лимита или уменьшения числа плиток нужно уметь пересоздать меньшего
        // размера: иначе одна привязка навсегда остаётся больше лимита устройства.
        let binding_limit = self.device.limits().max_storage_buffer_binding_size as u64;
        let need_new_fields = match &self.field_buf {
            Some(b) => b.size() < fsz.max(64) || b.size() > binding_limit,
            None => true,
        };
        if need_new_fields && fsz <= binding_limit {
            self.field_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_live_fields"),
                size: fsz.max(64),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let fb = Self::ensure_buf(&self.device, &mut self.field_buf, fsz.max(64), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_fields").clone();
        let paper_meta_bytes: Vec<u8> = if self.paper_active && !self.paper_meta.is_empty() { self.paper_meta.clone() } else { vec![0u8; 64] };
        let pmb = Self::ensure_buf(&self.device, &mut self.paper_buf, paper_meta_bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_paper_meta").clone();
        self.queue.write_buffer(&pmb, 0, &paper_meta_bytes);
        let paper_lut_bytes: Vec<u8> = if self.paper_active && !self.paper_lut.is_empty() { self.paper_lut.clone() } else { vec![0u8; 64] };
        let plb = Self::ensure_buf(&self.device, &mut self.paper_lut_buf, paper_lut_bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_paper_lut").clone();
        self.queue.write_buffer(&plb, 0, &paper_lut_bytes);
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
            let n_layers_below = self.below_ops.iter().filter(|o| o[0] == 3).count();
            let n_resources = self.below_resources.max(self.below_ops.iter().filter_map(|o| (o[4] != u32::MAX).then_some(o[4] as usize + 1)).max().unwrap_or(0));
            let stride = 2 + 9 * n_resources;
            let make_words = |base: usize, cnk: usize| -> Vec<u32> {
                let mut words = vec![0u32; 16];
                words[0] = cnk as u32;
                words[1] = self.below_ops.len() as u32;
                words[2] = n_layers_below as u32;
                words[3] = stride as u32;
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
                    let slots = &la_slots[i];
                    debug_assert_eq!(slots.len(), 9 * n_resources);
                    words.extend_from_slice(slots);
                }
                for op in &self.below_ops {
                    words.extend_from_slice(op);
                }
                words
            };
            let bind_compute = |jb: &wgpu::Buffer, padded: &wgpu::Buffer| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("gpu_live_compute"),
                    layout: &self.compute_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&atlas.view) },
                        wgpu::BindGroupEntry { binding: 2, resource: ub.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 3, resource: self.lut_buf.as_ref().unwrap().as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 4, resource: self.curve_buf.as_ref().unwrap().as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 5, resource: pb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 7, resource: padded.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 8, resource: fb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 9, resource: jb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 10, resource: tb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 11, resource: padded.as_entire_binding() },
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
                // Все пачки кодируются в тот же encoder кадра ПОСЛЕ копий атласа:
                // отдельный немедленный queue.submit ушёл бы на GPU раньше обновления
                // плиток слоя/предпросмотра и посчитал поле по устаревшему атласу.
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
                    encode_compute(encoder, &cb, cnk);
                    base += cnk;
                }
            }
        }
        if nk_det > 0 && details_slots.len() == nk_det {
            use wgpu::util::DeviceExt;
            let pad = self.details_pad;
            let sw = (TILE as i32 + 2 * pad) as u32;
            let sw_us = sw as usize;
            let n_layers_below = self.below_ops.iter().filter(|o| o[0] == 3).count();
            let n_resources = self.below_resources.max(self.below_ops.iter().filter_map(|o| (o[4] != u32::MAX).then_some(o[4] as usize + 1)).max().unwrap_or(0));
            let stride = 2 + 9 * n_resources;
            let bytes_per_tile = (sw_us * sw_us * 4) as u64;
            let max_chunk = (112u64 * 1024 * 1024 / bytes_per_tile.max(1)).max(1) as usize;
            let chunk_max = LA_CHUNK.min(max_chunk).max(1);
            let canvas = self.details_canvas;
            let param_base = self.details_param_base;
            let mut bg_word = [0u32; 4];
            let mut pl = [0f32; 3];
            for i in 0..4 {
                let mut b = [0u8; 4];
                b.copy_from_slice(&self.params[i * 4..i * 4 + 4]);
                let v = f32::from_le_bytes(b);
                bg_word[i] = v.to_bits();
                if i < 3 {
                    pl[i] = v;
                }
            }
            let paper_luma = pl[0] * 0.2126 + pl[1] * 0.7152 + pl[2] * 0.0722;
            let make_words = |base: usize, cnk: usize| -> Vec<u32> {
                let mut words = vec![0u32; 16];
                words[0] = cnk as u32;
                words[1] = self.below_ops.len() as u32;
                words[2] = pad as u32;
                words[3] = sw;
                words[4] = canvas.0.max(1) as u32;
                words[5] = canvas.1.max(1) as u32;
                words[6] = paper_luma.to_bits();
                words[7] = param_base;
                words[8] = stride as u32;
                words[10] = base as u32;
                words[12..16].copy_from_slice(&bg_word);
                for i in base..base + cnk {
                    let k = details_keys[i];
                    words.push(k.0 as u32);
                    words.push(k.1 as u32);
                    let slots = &details_slots[i];
                    debug_assert_eq!(slots.len(), 9 * n_resources);
                    words.extend_from_slice(slots);
                }
                for op in &self.below_ops {
                    words.extend_from_slice(op);
                }
                words
            };
            let dummy = Self::ensure_buf(&self.device, &mut self.padded_buf, 64, wgpu::BufferUsages::STORAGE, "gpu_live_details_dummy").clone();
            let tb = Self::ensure_buf(&self.device, &mut self.taps_buf, 64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_taps").clone();
            let dluma = Self::ensure_buf(
                &self.device,
                &mut self.details_luma_buf,
                (chunk_max as u64) * bytes_per_tile,
                wgpu::BufferUsages::STORAGE,
                "gpu_live_details_luma",
            )
            .clone();
            let bind_details = |jb: &wgpu::Buffer| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("gpu_live_details_compute"),
                    layout: &self.compute_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&atlas.view) },
                        wgpu::BindGroupEntry { binding: 2, resource: ub.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 3, resource: self.lut_buf.as_ref().unwrap().as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 4, resource: self.curve_buf.as_ref().unwrap().as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 5, resource: pb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 7, resource: dummy.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 8, resource: fb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 9, resource: jb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 10, resource: tb.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 11, resource: dluma.as_entire_binding() },
                    ],
                })
            };
            let encode_details = |encoder: &mut wgpu::CommandEncoder, cb: &wgpu::BindGroup, cnk: usize| {
                {
                    let mut cp = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_details_luma"), timestamp_writes: None });
                    cp.set_pipeline(&self.details_luma_pipeline);
                    cp.set_bind_group(0, cb, &[]);
                    cp.dispatch_workgroups(sw.div_ceil(8), sw.div_ceil(8), cnk as u32);
                }
                {
                    let mut cp = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_details_field"), timestamp_writes: None });
                    cp.set_pipeline(&self.details_field_pipeline);
                    cp.set_bind_group(0, cb, &[]);
                    cp.dispatch_workgroups(8, 8, cnk as u32);
                }
            };
            if nk_det <= chunk_max {
                let words = make_words(0, nk_det);
                let job_bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let jb = Self::ensure_buf(&self.device, &mut self.details_job_buf, job_bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_details_job").clone();
                self.queue.write_buffer(&jb, 0, &job_bytes);
                let cb = bind_details(&jb);
                encode_details(encoder, &cb, nk_det);
            } else {
                // Важно: считаем поле в общем encoder кадра, после копий атласа из
                // upload_staging/preview_copies (как и в ветке без разбиения). Отдельный
                // queue.submit здесь выполнился бы ДО копий и поле «Деталей» читалось бы
                // по старым/пустым плиткам — отсюда чёрные/белые/залитые квадраты.
                let mut base = 0usize;
                while base < nk_det {
                    let cnk = (nk_det - base).min(chunk_max);
                    let words = make_words(base, cnk);
                    let job_bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let jb = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("gpu_live_details_job_chunk"),
                        contents: &job_bytes,
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                    let cb = bind_details(&jb);
                    encode_details(encoder, &cb, cnk);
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
                wgpu::BindGroupEntry { binding: 3, resource: self.lut_buf.as_ref().unwrap().as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: self.curve_buf.as_ref().unwrap().as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: pb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: fb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 12, resource: pmb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 13, resource: plb.as_entire_binding() },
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

    pub(crate) fn set_lineart_keys(&mut self, keys: Vec<Key>, slots: Vec<Vec<u32>>) {
        self.la_keys = keys;
        self.la_slots = slots;
    }

    pub(crate) fn set_details_keys(&mut self, keys: Vec<Key>, slots: Vec<Vec<u32>>) {
        self.details_keys = keys;
        self.details_slots = slots;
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

pub(crate) fn set_params(st: &mut GpuState, bg: [f32; 4], stack: &GpuStack<'_>, isolate: bool, canvas: (i32, i32), paper: Option<&paint_core::canvas_paper::CanvasPaperFx>, post: (u32, [f32; 4], [f32; 4])) {
    st.set_params(bg, stack, isolate, canvas, paper, post);
}

pub(crate) fn make_display_tile(st: &GpuState, pixels: &[egui::Color32], options: egui::TextureOptions) -> Option<GpuTileTex> {
    st.new_display_tile(pixels, options)
}

pub(crate) fn submit(st: &mut GpuState, entries: Vec<[u32; 8]>, instances: Vec<[u32; 8]>, passes: Vec<(Arc<GpuTileInner>, usize, usize)>) {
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

pub(crate) fn op_entry(st: &mut GpuState, stack: &[GpuOp<'_>], si: usize, op: &GpuOp<'_>, slot: Option<u32>, key: Key) -> Option<[u32; 8]> {
    let kx = key.0 as u32;
    let ky = key.1 as u32;
    let adj = op_adj(op)?;
    let mask = st.ensure_mask(adj.uid, key, adj.mask);
    let mode = adj.mode;
    let opb = adj.opacity.to_bits();
    let base = param_base_of(stack, si);
    match op {
        GpuOp::Layer(_, ..) => slot.map(|slot| [slot, mode, opb, 0, kx, ky, mask, 0]),
        GpuOp::Brightness { .. } => Some([u32::MAX, mode, opb, bc_slot_of(stack, si), kx, ky, mask, base]),
        GpuOp::Curves { .. } => Some([u32::MAX - 1, mode, opb, curves_slot_of(stack, si), kx, ky, mask, 0]),
        GpuOp::Cmyk(..) => Some([TAG_CMYK, mode, opb, base, kx, ky, mask, 0]),
        GpuOp::Halftone(..) => Some([TAG_HALFTONE, mode, opb, base, kx, ky, mask, 0]),
        GpuOp::LineArt(..) => Some([TAG_LINEART, mode, opb, base, kx, ky, mask, 0]),
        GpuOp::Details(..) => None,
        GpuOp::Point { .. } => Some([TAG_POINT, mode, opb, base, kx, ky, mask, 0]),
        GpuOp::Chroma { .. } => None,
        GpuOp::ClipGroup { .. } => None,
    }
}

/// Соседние слоты атласа (3×3) для всех ресурсов стопки ниже `upto`: сначала пиксельные
/// плитки слоёв, затем плитки масок в порядке стопки. Порядок совпадает с `below_ops`
/// (`mask_res` — абсолютный индекс ресурса).
pub(crate) fn below_slots_for_key(
    st: &mut GpuState,
    stack: &[GpuOp<'_>],
    upto: usize,
    key: Key,
    canvas: (i32, i32),
    preview_uid: Option<u64>,
    preview_keys: &HashSet<Key>,
) -> Vec<u32> {
    let mut layers: Vec<&paint_core::layer::Layer> = Vec::new();
    let mut masks: Vec<(u64, &paint_core::tile::MaskMap)> = Vec::new();
    for op in &stack[..upto] {
        match op {
            GpuOp::Layer(l, ..) => {
                layers.push(l);
                if let Some(m) = &l.mask {
                    masks.push((l.uid, &m.hide));
                }
            }
            _ => {
                if let Some(adj) = op_adj(op) {
                    if let Some(m) = adj.mask {
                        masks.push((adj.uid, m));
                    }
                }
            }
        }
    }
    let n_res = layers.len() + masks.len();
    let mut slots = Vec::with_capacity(9 * n_res);
    // Заполняем по ресурсам, как этого ждёт WGSL: resource * 9 + (dy+1)*3 + (dx+1).
    slots.resize(9 * n_res, u32::MAX);
    for (ri, l) in layers.iter().enumerate() {
        for dy in -1..=1i32 {
            for dx in -1..=1i32 {
                let nk = (key.0 + dx, key.1 + dy);
                let in_doc = nk.0 >= 0
                    && nk.1 >= 0
                    && (nk.0 as i64) * (TILE as i64) < (canvas.0 as i64)
                    && (nk.1 as i64) * (TILE as i64) < (canvas.1 as i64);
                if !in_doc {
                    continue;
                }
                let slot = if preview_uid == Some(l.uid) && preview_keys.contains(&nk) {
                    st.ensure_preview_tile(l.uid, nk)
                } else {
                    st.ensure_tile(l.uid, nk, l.pixels.tiles.get(&nk))
                }
                .unwrap_or(u32::MAX);
                let si = (dy + 1) * 3 + (dx + 1);
                slots[ri * 9 + si as usize] = slot;
            }
        }
    }
    for (mi, &(uid, mask)) in masks.iter().enumerate() {
        let ri = layers.len() + mi;
        for dy in -1..=1i32 {
            for dx in -1..=1i32 {
                let nk = (key.0 + dx, key.1 + dy);
                let in_doc = nk.0 >= 0
                    && nk.1 >= 0
                    && (nk.0 as i64) * (TILE as i64) < (canvas.0 as i64)
                    && (nk.1 as i64) * (TILE as i64) < (canvas.1 as i64);
                if !in_doc {
                    continue;
                }
                let slot = st.ensure_mask(uid, nk, Some(mask));
                let si = (dy + 1) * 3 + (dx + 1);
                slots[ri * 9 + si as usize] = slot;
            }
        }
    }
    slots
}

/// Занять/найти места в атласе под плитки слоя для прямой записи с видеокарты
/// (пластика пишет искажённые плитки в атлас без чтения на процессор).
pub(crate) fn reserve_live_slots(uid: u64, keys: &[Key]) -> Option<(Arc<Atlas>, Vec<u32>)> {
    with_state(|st| {
        st.atlas.as_ref()?;
        let mut slots = Vec::with_capacity(keys.len());
        for &k in keys {
            let existing = st.slots.get(&(uid, k)).map(|s| s.slot);
            let slot = match existing {
                Some(s) => s,
                None => {
                    let s = st.alloc_slot()?;
                    st.slots.insert((uid, k), Slot { slot: s, last: st.frame });
                    s
                }
            };
            if let Some(v) = st.slots.get_mut(&(uid, k)) {
                v.last = st.frame;
            }
            st.used.insert(slot);
            slots.push(slot);
        }
        Some((st.atlas.as_ref()?.clone(), slots))
    })
    .flatten()
}

pub(crate) fn set_lineart_keys(st: &mut GpuState, keys: Vec<Key>, slots: Vec<Vec<u32>>) {
    st.set_lineart_keys(keys, slots);
}

pub(crate) fn set_details_keys(st: &mut GpuState, keys: Vec<Key>, slots: Vec<Vec<u32>>) {
    st.set_details_keys(keys, slots);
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

fn flush_atlas_uploads(st: &mut GpuState, encoder: &mut wgpu::CommandEncoder) {
    let Some(atlas) = st.atlas.clone() else { return };
    if st.upload_origins.is_empty() {
        st.upload_keys.clear();
        return;
    }
    if st.upload_staging.is_empty() {
        st.upload_origins.clear();
        st.upload_keys.clear();
        return;
    }
    let total = st.upload_staging.len() as u64;
    let ub = GpuState::ensure_buf(
        &st.device,
        &mut st.upload_buf,
        total.max(64),
        wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        "gpu_live_upload",
    )
    .clone();
    st.queue.write_buffer(&ub, 0, &st.upload_staging);
    for (i, origin) in st.upload_origins.drain(..).enumerate() {
        encoder.copy_buffer_to_texture(
            wgpu::ImageCopyBuffer {
                buffer: &ub,
                layout: wgpu::ImageDataLayout { offset: i as u64 * 64 * 64 * 8, bytes_per_row: Some(64 * 8), rows_per_image: Some(64) },
            },
            wgpu::ImageCopyTexture { texture: &atlas.texture, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
            wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        );
    }
    st.upload_staging.clear();
    st.upload_keys.clear();
}

fn layer_binary_bits(layer: &paint_core::layer::Layer) -> u32 {
    match layer.effect.as_ref() {
        Some(paint_core::effects::Effect::Binary { threshold, .. }) => {
            0x10000u32 | (*threshold).min(100) as u32
        }
        _ => 0,
    }
}
fn raw_layer_uid(uid: u64) -> u64 {
    uid ^ (1u64 << 62)
}

/// Записать параметры «Каймы» в fx и вернуть индекс vec4-записи (0 — не активно).
fn push_fringe_fx(layer: &paint_core::layer::Layer, fx: &mut Vec<f32>, code: u8) -> Option<u32> {
    match layer.effect.as_ref() {
        Some(paint_core::effects::Effect::Fringe { width, strength, .. }) if *strength > 0 => {
            let w = (*width).clamp(1, 15) as i32;
            let st = (*strength).min(100) as i32;
            let s2 = 2 * (st * 0x4000 / 100);
            let idx = (fx.len() / 4) as u32;
            fx.extend_from_slice(&[w as f32, s2 as f32, code as f32, 0.0]);
            Some(idx)
        }
        _ => None,
    }
}

fn layer_overlay_bits(layer: &paint_core::layer::Layer) -> u32 {
    match layer.styles.as_deref().and_then(|s| s.overlay) {
        Some(p) => {
            let op = p.opacity.min(100) as u32;
            if op == 0 {
                0
            } else {
                (op << 24) | ((p.color[2] as u32) << 16) | ((p.color[1] as u32) << 8) | p.color[0] as u32
            }
        }
        None => 0,
    }
}

struct ChainPlanOp {
    kind: u32,
    f1: u32,
    f2: u32,
    f3: u32,
    f4: u32,
    aux: u32,
    e6: u32,
    e7: u32,
    mask_res: u32,
    extra: u32,
    in_buf: u32,
    out_buf: u32,
    w_in: u32,
    w_out: u32,
    m_in: u32,
    m_out: u32,
}

struct ChainPlan<'a> {
    canvas: (i32, i32),
    total_margin: i32,
    max_w: u32,
    max_stride: u32,
    n_res: usize,
    n_ops: usize,
    side: usize,
    lstride: usize,
    fx: Vec<f32>,
    ops: Vec<ChainPlanOp>,
    layers: Vec<&'a paint_core::layer::Layer>,
    masks: Vec<(u64, &'a paint_core::tile::MaskMap)>,
    raw_layers: Vec<&'a paint_core::layer::Layer>,
    all_taps: Vec<[f32; 4]>,
    final_buf: u32,
}

fn make_chain_plan<'a>(doc: &Document, stack: &[GpuOp<'a>]) -> Option<ChainPlan<'a>> {
    let canvas = (doc.width as i32, doc.height as i32);
    let total_margin: i32 = stack
        .iter()
        .map(|op| match op {
            GpuOp::Details(d, _) => d.reach(canvas).max(0),
            GpuOp::Chroma { ca, .. } => ca.reach().max(0),
            GpuOp::LineArt(..) => paint_core::document::GPU_LINEART_MARGIN,
            GpuOp::Layer(l, ..) => paint_core::effects::fringe_reach(l),
            GpuOp::ClipGroup { base, clips, .. } => paint_core::effects::fringe_reach(base)
                .max(clips.iter().map(|c| paint_core::effects::fringe_reach(c.layer)).max().unwrap_or(0)),
            _ => 0,
        })
        .sum();
    if total_margin > paint_core::document::GPU_CHAIN_MAX_MARGIN || total_margin < 0 {
        return None;
    }
    let max_w = (TILE as i32 + 2 * total_margin) as u32;
    let max_stride = max_w * max_w;
    let mut n_layers = 0usize;
    let mut n_masks = 0usize;
    let mut n_raw = 0usize;
    for op in stack {
        match op {
            GpuOp::Layer(l, ..) => {
                n_layers += 1;
                if l.mask.is_some() {
                    n_masks += 1;
                }
                if paint_core::effects::fringe_reach(l) > 0 {
                    n_raw += 1;
                }
            }
            GpuOp::ClipGroup { base, clips, .. } => {
                n_layers += 1 + clips.len();
                if base.mask.is_some() {
                    n_masks += 1;
                }
                if paint_core::effects::fringe_reach(base) > 0 {
                    n_raw += 1;
                }
                for c in clips {
                    if c.layer.mask.is_some() {
                        n_masks += 1;
                    }
                    if paint_core::effects::fringe_reach(c.layer) > 0 {
                        n_raw += 1;
                    }
                }
            }
            _ => {
                if op_adj(op).is_some_and(|a| a.mask.is_some()) {
                    n_masks += 1;
                }
            }
        }
    }
    let n_res = n_layers + n_masks + n_raw;
    if n_res == 0 {
        return None;
    }
    let mut fx: Vec<f32> = Vec::new();
    let mut ops: Vec<ChainPlanOp> = Vec::new();
    let mut layers: Vec<&paint_core::layer::Layer> = Vec::new();
    let mut masks: Vec<(u64, &paint_core::tile::MaskMap)> = Vec::new();
    let mut raw_layers: Vec<&paint_core::layer::Layer> = Vec::new();
    let mut all_taps: Vec<[f32; 4]> = Vec::new();
    let mut cur_m = total_margin;
    let mut cur_buf = 0u32;
    let mut final_buf = 0u32;
    let mut mask_next = n_layers;
    let mut raw_next = n_layers + n_masks;
    let cmap_fx = doc.fx();
    let mut curve_slot = 0u32;
    let mut bc_slot = 0u32;
    for op in stack {
        let (kind, f1, f2, f3, f4, spatial_reach, mask_res, aux, e6, e7, extra) = if let GpuOp::ClipGroup { base, mode, opacity, clips } = op {
            let base_idx = layers.len() as u32;
            layers.push(base);
            let base_mask = if let Some(m) = &base.mask {
                let r = mask_next as u32;
                mask_next += 1;
                masks.push((base.uid, &m.hide));
                r
            } else {
                u32::MAX
            };
            let meta_off = (fx.len() / 4) as u32;
            let mut clip_records: Vec<usize> = Vec::with_capacity(clips.len());
            for c in clips {
                let ci = layers.len() as u32;
                layers.push(c.layer);
                let cmask = if let Some(m) = &c.layer.mask {
                    let r = mask_next as u32;
                    mask_next += 1;
                    masks.push((c.layer.uid, &m.hide));
                    r
                } else {
                    u32::MAX
                };
                let mut cmode_raw = c.mode;
                if let Some(paint_core::effects::Effect::Binary { threshold, .. }) = c.layer.effect.as_ref() {
                    cmode_raw |= 0x80u32 | (((*threshold).min(100) as u32) << 8);
                }
                let craw = if paint_core::effects::fringe_reach(c.layer) > 0 {
                    let rr = raw_next as u32;
                    raw_next += 1;
                    raw_layers.push(c.layer);
                    rr
                } else {
                    0u32
                };
                let rec_start = fx.len();
                clip_records.push(rec_start);
                fx.extend_from_slice(&[
                    f32::from_bits(ci),
                    f32::from_bits(cmode_raw),
                    f32::from_bits(c.opacity.to_bits()),
                    f32::from_bits(cmask),
                    f32::from_bits(craw),
                    f32::from_bits(0u32),
                    f32::from_bits(0u32),
                    f32::from_bits(0u32),
                ]);
            }
            let base_reach = paint_core::effects::fringe_reach(base);
            let (base_raw, base_meta) = if base_reach > 0 {
                let rr = raw_next as u32;
                raw_next += 1;
                raw_layers.push(base);
                let mi = push_fringe_fx(base, &mut fx, cmap_fx)?;
                (rr, mi + 1)
            } else {
                (layer_binary_bits(base), 0u32)
            };
            for (ci, c) in clips.iter().enumerate() {
                if paint_core::effects::fringe_reach(c.layer) > 0 {
                    let mi = push_fringe_fx(c.layer, &mut fx, cmap_fx)?;
                    fx[clip_records[ci] + 5] = f32::from_bits(mi + 1);
                }
            }
            let clip_reach = clips.iter().map(|c| paint_core::effects::fringe_reach(c.layer)).max().unwrap_or(0);
            (
                10u32,
                base_idx,
                *mode,
                opacity.to_bits(),
                meta_off,
                base_reach.max(clip_reach),
                base_mask,
                clips.len() as u32,
                layer_overlay_bits(base),
                base_raw,
                base_meta,
            )
        } else {
            let adj = op_adj(op)?;
            let mask_res = if let Some(m) = adj.mask {
                let r = mask_next as u32;
                mask_next += 1;
                masks.push((adj.uid, m));
                r
            } else {
                u32::MAX
            };
            let mode = adj.mode;
            let opb = adj.opacity.to_bits();
            let (kind, f1, f2, f3, f4, spatial_reach, aux, e7) = match op {
                GpuOp::Layer(l, lmode, loper) => {
                    let idx = layers.len() as u32;
                    layers.push(l);
                    let fr = paint_core::effects::fringe_reach(l);
                    let (fmeta, raw_res) = if fr > 0 {
                        let rr = raw_next as u32;
                        raw_next += 1;
                        raw_layers.push(l);
                        let mi = push_fringe_fx(l, &mut fx, cmap_fx)?;
                        (mi + 1, rr)
                    } else {
                        (0u32, 0u32)
                    };
                    (1u32, idx, *lmode, loper.to_bits(), fmeta, fr, layer_binary_bits(l), raw_res)
                }
                GpuOp::Cmyk(c, _) => {
                    let base = (fx.len() / 4) as u32;
                    let amt = |v: f32| (v / 100.0).clamp(-1.0, 1.0);
                    push_cmyk_fx(&mut fx, c.dot_size, c.angle, [amt(c.cyan), amt(c.magenta), amt(c.yellow), amt(c.black)]);
                    (2u32, base, mode, opb, 0u32, 0i32, 0u32, 0u32)
                }
                GpuOp::Halftone(h, _) => {
                    let base = (fx.len() / 4) as u32;
                    push_halftone_fx(&mut fx, h);
                    (3u32, base, mode, opb, 0u32, 0i32, 0u32, 0u32)
                }
                GpuOp::Curves { .. } => {
                    let slot = curve_slot;
                    curve_slot += 1;
                    (4u32, slot, mode, opb, 0u32, 0i32, 0u32, 0u32)
                }
                GpuOp::Brightness { brightness, contrast, .. } => {
                    let slot = bc_slot;
                    bc_slot += 1;
                    let base = (fx.len() / 4) as u32;
                    push_bc_fx(&mut fx, *brightness, *contrast);
                    (5u32, slot, mode, opb, base, 0i32, 0u32, 0u32)
                }
                GpuOp::Point { adjust, .. } => {
                    let base = (fx.len() / 4) as u32;
                    push_point_fx(&mut fx, adjust);
                    (6u32, base, mode, opb, 0u32, 0i32, 0u32, 0u32)
                }
                GpuOp::Details(d, _) => {
                    let base = (fx.len() / 4) as u32;
                    push_details_fx(&mut fx, d, canvas);
                    (7u32, base, d.reach(canvas).max(0) as u32, mode, opb, d.reach(canvas).max(0), 0u32, 0u32)
                }
                GpuOp::Chroma { ca, .. } => {
                    let base = (fx.len() / 4) as u32;
                    push_chroma_fx(&mut fx, ca);
                    let reach = ca.reach().max(0);
                    (8u32, base, reach as u32, mode, opb, reach, 0u32, 0u32)
                }
                GpuOp::LineArt(la, _) => {
                    let base = (fx.len() / 4) as u32;
                    push_lineart_fx(&mut fx, la);
                    let (taps, weight) = paint_core::adjust::line_art_taps(la.thickness);
                    let taps_off = all_taps.len() as u32;
                    for t in &taps {
                        let lin = t[1] * 28.0 + t[0];
                        all_taps.push([t[0], t[1], t[2], lin]);
                    }
                    fx[base as usize * 4 + 12] = taps_off as f32;
                    fx[base as usize * 4 + 13] = taps.len() as f32;
                    fx[base as usize * 4 + 14] = weight;
                    fx[base as usize * 4 + 15] = 0.0;
                    let reach = paint_core::document::GPU_LINEART_MARGIN;
                    (9u32, base, reach as u32, mode, opb, reach, 0u32, 0u32)
                }
                GpuOp::ClipGroup { .. } => return None,
            };
            let e6 = if let GpuOp::Layer(l, ..) = op { layer_overlay_bits(l) } else { 0 };
            (kind, f1, f2, f3, f4, spatial_reach, mask_res, aux, e6, e7, 0u32)
        };
        let w_out_margin = cur_m - spatial_reach;
        if w_out_margin < 0 {
            return None;
        }
        let w_in = (TILE as i32 + 2 * cur_m) as u32;
        let w_out = (TILE as i32 + 2 * w_out_margin) as u32;
        let spatial = spatial_reach > 0;
        let out_buf = if spatial { 1 - cur_buf } else { cur_buf };
        ops.push(ChainPlanOp {
            kind,
            f1,
            f2,
            f3,
            f4,
            aux,
            e6,
            e7,
            mask_res,
            extra,
            in_buf: cur_buf,
            out_buf,
            w_in,
            w_out,
            m_in: cur_m as u32,
            m_out: w_out_margin as u32,
        });
        if spatial {
            cur_m = w_out_margin;
            cur_buf = out_buf;
            final_buf = cur_buf;
        }
    }
    if cur_m != 0 || mask_next != n_layers + n_masks || raw_next != n_res {
        return None;
    }
    let ceil_tiles = (total_margin + TILE as i32 - 1) / TILE as i32;
    let side = (2 * ceil_tiles + 1) as usize;
    let lstride = side * side * n_res;
    let n_ops = ops.len();
    Some(ChainPlan {
        canvas,
        total_margin,
        max_w,
        max_stride,
        n_res,
        n_ops,
        side,
        lstride,
        fx,
        ops,
        layers,
        masks,
        raw_layers,
        all_taps,
        final_buf,
    })
}

fn fill_chain_slots(
    st: &mut GpuState,
    doc: &Document,
    plan: &ChainPlan,
    keys: &[Key],
    preview_uid: Option<u64>,
    preview_keys: &HashSet<Key>,
    mut preview_copies: Option<&mut Vec<(Key, u32)>>,
) -> Vec<u32> {
    let n_keys = keys.len();
    let mut slots_all = vec![u32::MAX; n_keys * plan.lstride];
    let half = ((plan.side - 1) / 2) as i32;
    for (ki, &k) in keys.iter().enumerate() {
        let row = &mut slots_all[ki * plan.lstride..(ki + 1) * plan.lstride];
        for (li, l) in plan.layers.iter().enumerate() {
            for oy in -half..=half {
                for ox in -half..=half {
                    let nk = (k.0 + ox, k.1 + oy);
                    if nk.0 < 0
                        || nk.1 < 0
                        || (nk.0 as i64) * (TILE as i64) >= doc.width as i64
                        || (nk.1 as i64) * (TILE as i64) >= doc.height as i64
                    {
                        continue;
                    }
                    let slot = if Some(l.uid) == preview_uid && preview_keys.contains(&nk) {
                        let s = st.ensure_preview_tile(l.uid, nk);
                        if let (Some(slot), Some(pc)) = (s, preview_copies.as_deref_mut()) {
                            pc.push((nk, slot));
                        }
                        s
                    } else {
                        st.ensure_tile(l.uid, nk, l.pixels.tiles.get(&nk))
                    };
                    let Some(slot) = slot else { continue };
                    let si = ((oy + half) as usize) * plan.side + (ox + half) as usize;
                    row[li * plan.side * plan.side + si] = slot;
                }
            }
        }
        let n_layers = plan.layers.len();
        for (mi, &(uid, mask)) in plan.masks.iter().enumerate() {
            let ri = n_layers + mi;
            for oy in -half..=half {
                for ox in -half..=half {
                    let nk = (k.0 + ox, k.1 + oy);
                    if nk.0 < 0
                        || nk.1 < 0
                        || (nk.0 as i64) * (TILE as i64) >= doc.width as i64
                        || (nk.1 as i64) * (TILE as i64) >= doc.height as i64
                    {
                        continue;
                    }
                    let slot = st.ensure_mask(uid, nk, Some(mask));
                    if slot == u32::MAX {
                        continue;
                    }
                    let si = ((oy + half) as usize) * plan.side + (ox + half) as usize;
                    row[ri * plan.side * plan.side + si] = slot;
                }
            }
        }
        let raw_base = plan.layers.len() + plan.masks.len();
        for (ri, l) in plan.raw_layers.iter().enumerate() {
            let res = raw_base + ri;
            let ruid = raw_layer_uid(l.uid);
            for oy in -half..=half {
                for ox in -half..=half {
                    let nk = (k.0 + ox, k.1 + oy);
                    if nk.0 < 0
                        || nk.1 < 0
                        || (nk.0 as i64) * (TILE as i64) >= doc.width as i64
                        || (nk.1 as i64) * (TILE as i64) >= doc.height as i64
                    {
                        continue;
                    }
                    let slot = if Some(l.uid) == preview_uid && preview_keys.contains(&nk) {
                        let s = st.ensure_preview_tile(ruid, nk);
                        if let (Some(slot), Some(pc)) = (s, preview_copies.as_deref_mut()) {
                            pc.push((nk, slot));
                        }
                        s
                    } else {
                        st.ensure_tile(ruid, nk, l.pixels.tiles.get(&nk))
                    };
                    let Some(slot) = slot else { continue };
                    let si = ((oy + half) as usize) * plan.side + (ox + half) as usize;
                    row[res * plan.side * plan.side + si] = slot;
                }
            }
        }
    }
    slots_all
}

fn encode_chain_compute(
    st: &mut GpuState,
    plan: &ChainPlan,
    keys: &[Key],
    slots_all: &[u32],
    enc: &mut wgpu::CommandEncoder,
    pack_out: bool,
) -> Option<()> {
    let n_keys = keys.len();
    if n_keys == 0 {
        return None;
    }
    let n_ops = plan.n_ops;
    let max_w = plan.max_w;
    let max_stride = plan.max_stride;
    let total_margin = plan.total_margin;
    let side = plan.side;
    let lstride = plan.lstride;
    let n_res = plan.n_res;
    let canvas = plan.canvas;
    let params_buf = GpuState::ensure_buf(&st.device, &mut st.uniform_buf, 96, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_params").clone();
    st.queue.write_buffer(&params_buf, 0, &st.params);
    let fx_bytes: Vec<u8> = plan.fx.iter().flat_map(|v| v.to_le_bytes()).collect();
    let fx_write = if fx_bytes.is_empty() { vec![0u8; 64] } else { fx_bytes };
    let fx_buf = GpuState::ensure_buf(&st.device, &mut st.param_buf, fx_write.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_fx").clone();
    st.queue.write_buffer(&fx_buf, 0, &fx_write);
    let taps_bytes: Vec<u8> = plan.all_taps.iter().flat_map(|t| t.iter().flat_map(|v| v.to_le_bytes())).collect();
    let taps_write = if taps_bytes.is_empty() { vec![0u8; 64] } else { taps_bytes };
    let chain_taps = GpuState::ensure_buf(&st.device, &mut st.chain_taps_buf, taps_write.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_taps").clone();
    st.queue.write_buffer(&chain_taps, 0, &taps_write);
    let paper_meta_bytes: Vec<u8> = if st.paper_active && !st.paper_meta.is_empty() { st.paper_meta.clone() } else { vec![0u8; 64] };
    let paper_buf = GpuState::ensure_buf(&st.device, &mut st.paper_buf, paper_meta_bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_paper_meta").clone();
    st.queue.write_buffer(&paper_buf, 0, &paper_meta_bytes);
    let paper_lut_bytes: Vec<u8> = if st.paper_active && !st.paper_lut.is_empty() { st.paper_lut.clone() } else { vec![0u8; 64] };
    let paper_lut_buf = GpuState::ensure_buf(&st.device, &mut st.paper_lut_buf, paper_lut_bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_paper_lut").clone();
    st.queue.write_buffer(&paper_lut_buf, 0, &paper_lut_bytes);

    let per_key_bytes = (max_stride as u64) * 16;
    let storage_limit = (st.device.limits().max_storage_buffer_binding_size as u64).min(128 * 1024 * 1024);
    if per_key_bytes > storage_limit {
        return None;
    }
    let budget = (storage_limit * 3 / 4).max(per_key_bytes);
    // Верхняя граница пачки: 256 плиток достаточно, чтобы большой мазок на 3000×3000
    // укладывался в считанные залпы, а не в сотни отдельных submit'ов по 16 плиток.
    let CHUNK: usize = ((budget / per_key_bytes.max(1)) as usize).clamp(1, 256);
    const ALIGN: u64 = 256;
    let align_up = |v: u64| -> u64 { (v + ALIGN - 1) / ALIGN * ALIGN };
    let mut job_bytes_vec: Vec<Vec<u8>> = Vec::new();
    let mut slots_bytes_vec: Vec<Vec<u8>> = Vec::new();
    let mut job_offs: Vec<u64> = Vec::new();
    let mut job_sizes: Vec<u64> = Vec::new();
    let mut slots_offs: Vec<u64> = Vec::new();
    let mut slots_sizes: Vec<u64> = Vec::new();
    let mut cur_job_off = 0u64;
    let mut cur_slots_off = 0u64;
    for (ci, chunk) in keys.chunks(CHUNK).enumerate() {
        let n = chunk.len() as u32;
        let tiles_base = 16u32 + 16u32 * n_ops as u32;
        let u32_count = tiles_base + 2 * n;
        let mut j = vec![0u32; u32_count as usize];
        j[0] = n;
        j[1] = n_ops as u32;
        j[2] = n_res as u32;
        j[3] = total_margin as u32;
        j[4] = canvas.0.max(1) as u32;
        j[5] = canvas.1.max(1) as u32;
        j[6] = side as u32;
        j[7] = 16;
        j[8] = tiles_base;
        j[10] = lstride as u32;
        j[11] = max_w;
        j[12] = max_stride;
        j[15] = plan.final_buf;
        for (oi, op) in plan.ops.iter().enumerate() {
            let ob = 16 + oi * 16;
            j[ob] = op.kind;
            j[ob + 1] = op.f1;
            j[ob + 2] = op.f2;
            j[ob + 3] = op.f3;
            j[ob + 4] = op.f4;
            j[ob + 5] = op.aux;
            j[ob + 6] = op.e6;
            j[ob + 7] = op.e7;
            j[ob + 8] = op.in_buf;
            j[ob + 9] = op.out_buf;
            j[ob + 10] = op.w_in;
            j[ob + 11] = op.w_out;
            j[ob + 12] = op.m_in;
            j[ob + 13] = op.m_out;
            j[ob + 14] = op.mask_res;
            j[ob + 15] = op.extra;
        }
        for (i, k) in chunk.iter().enumerate() {
            j[(tiles_base + 2 * i as u32) as usize] = k.0 as u32;
            j[(tiles_base + 2 * i as u32 + 1) as usize] = k.1 as u32;
        }
        let jb: Vec<u8> = j.iter().flat_map(|v| v.to_le_bytes()).collect();
        job_offs.push(cur_job_off);
        job_sizes.push(jb.len() as u64);
        cur_job_off += align_up(jb.len() as u64);
        job_bytes_vec.push(jb);
        let start = ci * CHUNK;
        let sb: Vec<u8> = slots_all[start * lstride..(start + chunk.len()) * lstride]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        slots_offs.push(cur_slots_off);
        slots_sizes.push(sb.len() as u64);
        cur_slots_off += align_up(sb.len() as u64);
        slots_bytes_vec.push(sb);
    }
    let job_buf = GpuState::ensure_buf(&st.device, &mut st.chain_job_buf, cur_job_off.max(64), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_job").clone();
    let slots_buf = GpuState::ensure_buf(&st.device, &mut st.chain_slots_buf, cur_slots_off.max(64), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_slots").clone();
    for i in 0..job_bytes_vec.len() {
        st.queue.write_buffer(&job_buf, job_offs[i], &job_bytes_vec[i]);
        st.queue.write_buffer(&slots_buf, slots_offs[i], &slots_bytes_vec[i]);
    }
    let abytes = (CHUNK as u64) * (max_stride as u64) * 16;
    let a_buf = GpuState::ensure_buf(&st.device, &mut st.chain_a_buf, abytes.max(64), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_a").clone();
    let b_buf = GpuState::ensure_buf(&st.device, &mut st.chain_b_buf, abytes.max(64), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_b").clone();
    let total_out = (n_keys as u64) * 64 * 64 * 4;
    let out_buf = GpuState::ensure_buf(&st.device, &mut st.chain_out_buf, total_out.max(64), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_out").clone();
    let dyn_align = st.device.limits().min_uniform_buffer_offset_alignment.max(16) as u64;
    let stage_size = n_ops.max(1) as u64 * dyn_align;
    let stage_buf = GpuState::ensure_buf(&st.device, &mut st.chain_stage_buf, stage_size.max(64), wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_stage").clone();
    let mut stage_data = vec![0u8; stage_size.max(64) as usize];
    for oi in 0..n_ops {
        let off = (oi as u64 * dyn_align) as usize;
        if off + 4 <= stage_data.len() {
            stage_data[off..off + 4].copy_from_slice(&(oi as u32).to_le_bytes());
        }
    }
    st.queue.write_buffer(&stage_buf, 0, &stage_data);
    let atlas = st.atlas.clone()?;

    let mut bind_groups = Vec::with_capacity(job_bytes_vec.len());
    for i in 0..job_bytes_vec.len() {
        let out_off = (i * CHUNK * 64 * 64 * 4) as u64;
        let out_size = (keys.chunks(CHUNK).nth(i).map(|c| c.len()).unwrap_or(0) * 64 * 64 * 4) as u64;
        let bg = st.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_live_chain"),
            layout: &st.chain_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&atlas.view) },
                wgpu::BindGroupEntry { binding: 2, resource: params_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: st.lut_buf.as_ref().unwrap().as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: st.curve_buf.as_ref().unwrap().as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: fx_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: a_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &job_buf, offset: job_offs[i], size: wgpu::BufferSize::new(job_sizes[i]) }) },
                wgpu::BindGroupEntry { binding: 10, resource: chain_taps.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 12, resource: paper_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 13, resource: paper_lut_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 15, resource: b_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 17, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &slots_buf, offset: slots_offs[i], size: wgpu::BufferSize::new(slots_sizes[i]) }) },
                wgpu::BindGroupEntry { binding: 18, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &out_buf, offset: out_off, size: wgpu::BufferSize::new(out_size) }) },
                wgpu::BindGroupEntry { binding: 19, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &stage_buf, offset: 0, size: wgpu::BufferSize::new(16) }) },
            ],
        });
        bind_groups.push(bg);
    }
    for (ci, chunk) in keys.chunks(CHUNK).enumerate() {
        let n = chunk.len() as u32;
        let bg = &bind_groups[ci];
        {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_chain_fill"), timestamp_writes: None });
            cp.set_pipeline(&st.chain_fill_pipeline);
            cp.set_bind_group(0, bg, &[0]);
            cp.dispatch_workgroups(max_w.div_ceil(8), max_w.div_ceil(8), n);
        }
        for oi in 0..n_ops {
            let wout = plan.ops[oi].w_out;
            let off = (oi as u64 * dyn_align) as u32;
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_chain_apply"), timestamp_writes: None });
            cp.set_pipeline(&st.chain_apply_pipeline);
            cp.set_bind_group(0, bg, &[off]);
            cp.dispatch_workgroups(wout.div_ceil(8), wout.div_ceil(8), n);
        }
        if pack_out {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_chain_out"), timestamp_writes: None });
            cp.set_pipeline(&st.chain_out_pipeline);
            cp.set_bind_group(0, bg, &[0]);
            cp.dispatch_workgroups(8, 8, n);
        }
    }
    Some(())
}

fn chroma_fast_sig(st: &GpuState, stack: &[GpuOp<'_>], doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    st.params.hash(&mut h);
    doc.width.hash(&mut h);
    doc.height.hash(&mut h);
    st.paper_active.hash(&mut h);
    (stack.len() as u32).hash(&mut h);
    for op in stack {
        match op {
            GpuOp::ClipGroup { base, mode, opacity, clips } => {
                10u32.hash(&mut h);
                base.uid.hash(&mut h);
                mode.hash(&mut h);
                opacity.to_bits().hash(&mut h);
                (clips.len() as u32).hash(&mut h);
                for c in clips.iter() {
                    c.layer.uid.hash(&mut h);
                    c.mode.hash(&mut h);
                    c.opacity.to_bits().hash(&mut h);
                }
            }
            _ => {
                if let Some(a) = op_adj(op) {
                    a.uid.hash(&mut h);
                    a.mode.hash(&mut h);
                    a.opacity.to_bits().hash(&mut h);
                    a.mask.is_some().hash(&mut h);
                }
                match op {
                    GpuOp::Layer(..) => 1u32,
                    GpuOp::Brightness { .. } => 5,
                    GpuOp::Curves { .. } => 4,
                    GpuOp::Cmyk(_, _) => 2,
                    GpuOp::Halftone(_, _) => 3,
                    GpuOp::LineArt(_, _) => 6,
                    GpuOp::Details(_, _) => 7,
                    GpuOp::Chroma { .. } => 8,
                    GpuOp::Point { .. } => 9,
                    GpuOp::ClipGroup { .. } => 10,
                }
                .hash(&mut h);
            }
        }
    }
    h.finish()
}

/// Выделенный путь живого показа стопки с верхней коррекцией «色散»: нижняя часть стопки
/// (только точечные операции) считается в f32-кэш по плиткам, а «色散» одним проходом
/// читает соседние плитки кэша. Возвращает `None`, если стопка не подходит (тогда
/// вызывающий использует общую цепочечную ветку), `Some(false)` — ошибка/нехватка кэша
/// (откат на CPU), `Some(true)` — кадр отрисован.
pub(crate) fn render_live_chroma_fast(
    st: &mut GpuState,
    doc: &Document,
    stack: &[GpuOp<'_>],
    level: u32,
    targets: &[(Arc<GpuTileInner>, (i32, i32), Vec<Key>)],
    preview_uid: Option<u64>,
    preview_keys: &HashSet<Key>,
    preview_changed: &HashSet<Key>,
) -> Option<bool> {
    let tr = std::env::var_os("PAINT_CHROMA_TRACE").is_some();
    let tr_t0 = std::time::Instant::now();
    let mut tr_mark = tr_t0;
    let mut tr_cache = 0.0f64;
    let mut tr_base = 0.0f64;
    let mut tr_job = 0.0f64;
    let mut tr_blit = 0.0f64;
    if tr { tr_mark = std::time::Instant::now(); }
    let Some(GpuOp::Chroma { ca, .. }) = stack.last() else { return None };
    let base_stack = &stack[..stack.len() - 1];
    if base_stack.iter().any(|op| matches!(op, GpuOp::Chroma { .. })) {
        return None;
    }
    let Some(base_plan) = make_chain_plan(doc, base_stack) else { return None };
    if base_plan.total_margin != 0 || !base_plan.raw_layers.is_empty() || base_plan.final_buf != 0 {
        return None;
    }
    if targets.is_empty() {
        return Some(true);
    }
    // Только реально лежащие в видеопамяти плитки считаем предпросмотром; остальные читаем
    // из зафиксированных плиток слоя (иначе копирование молча пропустит ключ и в атласе
    // останется пустой/старый слот — тот самый белый квадрат).
    let filtered_preview = if preview_uid.is_some() { crate::gpu_tip::vram_views_present(preview_keys) } else { None };
    let preview_keys: &HashSet<Key> = filtered_preview.as_ref().unwrap_or(preview_keys);
    let canvas = (doc.width.max(1) as i32, doc.height.max(1) as i32);
    let tw = (canvas.0 + 63) / 64;
    let th = (canvas.1 + 63) / 64;
    let grid_len = (tw.max(0) as usize) * (th.max(0) as usize);
    if st.chroma_grid_w != tw || st.chroma_grid_h != th {
        st.chroma_grid_w = tw;
        st.chroma_grid_h = th;
        st.chroma_grid = vec![u32::MAX; grid_len];
        st.chroma_cache_reset();
    } else if st.chroma_grid.len() != grid_len {
        st.chroma_grid = vec![u32::MAX; grid_len];
        st.chroma_cache_reset();
    }
    let grid_idx = |k: Key| -> Option<usize> {
        if k.0 >= 0 && k.1 >= 0 && k.0 < tw && k.1 < th {
            Some((k.1 * tw + k.0) as usize)
        } else {
            None
        }
    };
    let sig = chroma_fast_sig(st, stack, doc);
    if st.chroma_cache_sig != sig {
        st.chroma_cache_reset();
        st.chroma_cache_sig = sig;
    }
    // Только изменившиеся базовые плитки теряют слот в кэше. Остальные (включая соседей
    // в пределах reach) остаются в f32-кэше между кадрами и не пересчитываются заново.
    for k in preview_changed {
        if let Some(i) = grid_idx(*k) {
            let slot = st.chroma_grid[i];
            if slot != u32::MAX {
                st.chroma_grid[i] = u32::MAX;
                st.chroma_cache_free.push(slot);
                st.chroma_slot_last[slot as usize] = 0;
            }
        }
    }
    let cs = TILE as i32 >> level;
    let mut key_index: HashMap<Key, u32> = HashMap::new();
    let mut all_keys: Vec<Key> = Vec::new();
    let mut per_target: Vec<Vec<(u32, i32, i32)>> = Vec::with_capacity(targets.len());
    for (_, dk, keys) in targets {
        let mut v = Vec::new();
        for &k in keys {
            let (ox, oy) = key_origin(k, *dk, level);
            // Keys outside the document tile grid (the reach ring spills past the canvas edge)
            // have no layer tile and no chroma_grid cell; keep them out of all_keys so the fast
            // path never indexes chroma_grid[(k.1 * tw + k.0)] out of bounds.
            if k.0 < 0 || k.1 < 0 || k.0 >= (doc.width as i32 + TILE as i32 - 1) / TILE as i32 || k.1 >= (doc.height as i32 + TILE as i32 - 1) / TILE as i32 {
                continue;
            }
            if ox < 0 || oy < 0 || ox + cs > 256 || oy + cs > 256 {
                continue;
            }
            let idx = if let Some(&i) = key_index.get(&k) {
                i
            } else {
                let i = all_keys.len() as u32;
                all_keys.push(k);
                key_index.insert(k, i);
                i
            };
            v.push((idx, ox, oy));
        }
        per_target.push(v);
    }
    if all_keys.is_empty() {
        return Some(true);
    }
    let reach = ca.reach().max(0);
    let half = (reach + TILE as i32 - 1) / TILE as i32;
    let side = 2 * half + 1;

    // Все исходные плитки, которые понадобятся «色散» для целей этого кадра.
    let mut required_mark = vec![false; grid_len];
    for &k in &all_keys {
        for oy in -half..=half {
            let ny = k.1 + oy;
            if ny < 0 || ny >= th { continue; }
            for ox in -half..=half {
                let nx = k.0 + ox;
                if nx >= 0 && nx < tw {
                    required_mark[(ny * tw + nx) as usize] = true;
                }
            }
        }
    }
    let mut required: Vec<Key> = Vec::new();
    for x in 0..tw {
        for y in 0..th {
            if required_mark[(y * tw + x) as usize] {
                required.push((x, y));
            }
        }
    }
    // Кэш растёт под фактическое число исходных плиток кадра (огромный мазок на 3000×3000
    // требует все ~2200 плиток), вплоть до лимита storage-binding видеокарты и 512 МиБ.
    // Раньше был жёсткий предел 1024 слота: на большом мазке путь молча отдавал кадр
    // общему цепочечному проходу и снова появлялись отстающие квадраты.
    let slot_bytes = 4096u64 * 16;
    let cache_limit = (st.device.limits().max_storage_buffer_binding_size as u64).min(512 * 1024 * 1024);
    let max_slots = (cache_limit / slot_bytes).min(u32::MAX as u64) as u32;
    if required.len() as u32 > max_slots {
        st.chroma_cache_reset();
        return None;
    }
    if st.chroma_cache_buf.is_none() || st.chroma_cache_cap < required.len() as u32 {
        let want = (required.len() as u32).max(64);
        let cap = want.checked_next_power_of_two().unwrap_or(max_slots).min(max_slots).max(want);
        let buf = st.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_live_chroma_cache"),
            size: cap as u64 * slot_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        st.chroma_cache_buf = Some(buf);
        st.chroma_cache_cap = cap;
        st.chroma_cache_reset();
        st.chroma_cache_sig = sig;
    }
    st.chroma_cache_frame += 1;
    let cf = st.chroma_cache_frame;
    let mut need_refresh: Vec<Key> = Vec::new();
    for &k in &required {
        let gi = (k.1 * tw + k.0) as usize;
        let slot = st.chroma_grid[gi];
        if slot == u32::MAX {
            let slot = if let Some(s) = st.chroma_cache_free.pop() {
                s
            } else {
                let mut victim_slot = u32::MAX;
                for s in 0..st.chroma_cache_cap {
                    let last = st.chroma_slot_last[s as usize];
                    if last != 0 && last != cf {
                        victim_slot = s;
                        break;
                    }
                }
                if victim_slot == u32::MAX {
                    // В кадре больше исходных плиток, чем слотов кэша: не пересчитываем через
                    // CPU, а отдаём кадр общему цепному GPU-пути (он без ограничения слотов).
                    st.chroma_cache_reset();
                    return None;
                }
                let victim_key = st.chroma_slot_key[victim_slot as usize];
                if let Some(vi) = grid_idx(victim_key) {
                    st.chroma_grid[vi] = u32::MAX;
                }
                victim_slot
            };
            if slot == u32::MAX {
                st.chroma_cache_reset();
                return None;
            }
            st.chroma_grid[gi] = slot;
            st.chroma_slot_last[slot as usize] = cf;
            st.chroma_slot_key[slot as usize] = k;
            need_refresh.push(k);
        } else {
            st.chroma_slot_last[slot as usize] = cf;
            if preview_uid.is_some() && preview_keys.contains(&k) && preview_changed.contains(&k) {
                need_refresh.push(k);
            }
        }
    }
    let mut fail = false;
    if tr { tr_cache = tr_mark.elapsed().as_secs_f64() * 1000.0; tr_mark = std::time::Instant::now(); }
    if !need_refresh.is_empty() {
        let mut caller_copies = std::mem::take(&mut st.preview_copies);
        if !caller_copies.is_empty() {
            caller_copies.retain(|(k, _)| crate::gpu_tip::vram_views_ready(&[*k]));
            caller_copies.sort_unstable();
            caller_copies.dedup();
        }
        let mut caller_done = false;
        // Та же формула, что и внутренняя CHUNK в encode_chain_compute: одна внешняя пачка
        // = ровно одна внутренняя, поэтому слоты результата в chain_a_buf не перетираются.
        let storage_limit = (st.device.limits().max_storage_buffer_binding_size as u64).min(128 * 1024 * 1024);
        let per_key_bytes = (base_plan.max_stride as u64) * 16;
        let budget = (storage_limit * 3 / 4).max(per_key_bytes);
        let base_chunk = ((budget / per_key_bytes.max(1)) as usize).clamp(1, 256);
        for chunk in need_refresh.chunks(base_chunk) {
            let mut fill_copies: Vec<(Key, u32)> = Vec::new();
            let slots_all = fill_chain_slots(st, doc, &base_plan, chunk, preview_uid, preview_keys, Some(&mut fill_copies));
            let mut enc = st.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_chroma_base") });
            flush_atlas_uploads(st, &mut enc);
            if let Some(atlas) = st.atlas.clone() {
                let mut copies: Vec<(Key, u32)> = Vec::new();
                if !caller_done {
                    copies.extend(caller_copies.iter().copied());
                    caller_done = true;
                }
                copies.extend(fill_copies);
                if !copies.is_empty() {
                    copies.sort_unstable();
                    copies.dedup();
                    let ck: Vec<Key> = copies.iter().map(|c| c.0).collect();
                    if !crate::gpu_tip::vram_views_ready(&ck)
                        || !crate::gpu_tip::copy_vram_views_to_atlas(&copies, &atlas.texture, &mut enc)
                    {
                        fail = true;
                        break;
                    }
                }
            }
            if encode_chain_compute(st, &base_plan, chunk, &slots_all, &mut enc, false).is_none() {
                fail = true;
                break;
            }
            let mut cj = Vec::with_capacity(1 + chunk.len());
            cj.push(chunk.len() as u32);
            for k in chunk {
                cj.push(grid_idx(*k).map(|i| st.chroma_grid[i]).filter(|s| *s != u32::MAX).unwrap_or(0));
            }
            let cj_bytes: Vec<u8> = cj.iter().flat_map(|v| v.to_le_bytes()).collect();
            if st.chain_a_buf.is_none() || st.chroma_cache_buf.is_none() {
                fail = true;
                break;
            }
            let cj_ref = GpuState::ensure_buf(&st.device, &mut st.chroma_copy_job_buf, cj_bytes.len().max(16) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chroma_copy_job");
            st.queue.write_buffer(cj_ref, 0, &cj_bytes);
            let copy_bg = {
                let src_buf = st.chain_a_buf.as_ref().unwrap();
                let cache_buf = st.chroma_cache_buf.as_ref().unwrap();
                st.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("gpu_live_chroma_cache_copy"),
                    layout: &st.chroma_copy_pipeline.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: src_buf.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: cache_buf.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 2, resource: cj_ref.as_entire_binding() },
                    ],
                })
            };
            {
                let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_chroma_cache_copy"), timestamp_writes: None });
                cp.set_pipeline(&st.chroma_copy_pipeline);
                cp.set_bind_group(0, &copy_bg, &[]);
                cp.dispatch_workgroups(8, 8, chunk.len() as u32);
            }
            st.queue.submit(Some(enc.finish()));
        }
        if fail {
            st.chroma_cache_reset();
            return Some(false);
        }
    }
    let Some(atlas) = st.atlas.clone() else {
        st.chroma_cache_reset();
        return Some(false);
    };
    if tr { tr_base = tr_mark.elapsed().as_secs_f64() * 1000.0; tr_mark = std::time::Instant::now(); }
    let nt = all_keys.len() as u32;
    let table_base = 16u32 + nt * 8u32;
    let table_len = nt * (side as u32) * (side as u32);
    let mut job_data = std::mem::take(&mut st.chroma_job_data);
    job_data.clear();
    job_data.resize((table_base + table_len) as usize, 0);
    job_data[0] = nt;
    job_data[1] = side as u32;
    job_data[2] = half as u32;
    job_data[3] = canvas.0.max(1) as u32;
    job_data[4] = canvas.1.max(1) as u32;
    let mut fx = Vec::with_capacity(8);
    push_chroma_fx(&mut fx, ca);
    for i in 0..6 {
        job_data[5 + i] = fx.get(i).copied().unwrap_or(0.0).to_bits();
    }
    let Some(chroma_adj) = op_adj(&stack[stack.len() - 1]) else {
        st.chroma_cache_reset();
        return Some(false);
    };
    for (i, &k) in all_keys.iter().enumerate() {
        let tbase = table_base + i as u32 * (side as u32) * (side as u32);
        for oy in -half..=half {
            let ny = k.1 + oy;
            let row = tbase + ((oy + half) as u32) * (side as u32);
            if ny < 0 || ny >= th {
                for ox in -half..=half {
                    job_data[(row + (ox + half) as u32) as usize] = u32::MAX;
                }
                continue;
            }
            for ox in -half..=half {
                let nx = k.0 + ox;
                let s = if nx >= 0 && nx < tw {
                    st.chroma_grid[(ny * tw + nx) as usize]
                } else {
                    u32::MAX
                };
                job_data[(row + (ox + half) as u32) as usize] = s;
            }
        }
        let mask_slot = if chroma_adj.mask.is_some() {
            st.ensure_mask(chroma_adj.uid, k, chroma_adj.mask)
        } else {
            u32::MAX
        };
        let mb = (16 + i as u32 * 8) as usize;
        job_data[mb] = k.0 as u32;
        job_data[mb + 1] = k.1 as u32;
        job_data[mb + 2] = chroma_adj.mode;
        job_data[mb + 3] = chroma_adj.opacity.to_bits();
        job_data[mb + 4] = mask_slot;
        job_data[mb + 5] = tbase;
        job_data[mb + 6] = st.chroma_grid[(k.1 * tw + k.0) as usize];
        job_data[mb + 7] = 0;
    }
    if tr { tr_job = tr_mark.elapsed().as_secs_f64() * 1000.0; tr_mark = std::time::Instant::now(); }
    let job_buf = GpuState::ensure_buf(&st.device, &mut st.chroma_job_buf, (job_data.len() * 4).max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chroma_job").clone();
    {
        // x86/ARM Windows: little-endian, тот же порядок байт, что `to_le_bytes`.
        let job_bytes: &[u8] = unsafe { std::slice::from_raw_parts(job_data.as_ptr() as *const u8, job_data.len() * 4) };
        st.queue.write_buffer(&job_buf, 0, job_bytes);
    }
    st.chroma_job_data = job_data;
    let params_buf = GpuState::ensure_buf(&st.device, &mut st.uniform_buf, 96, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_params").clone();
    st.queue.write_buffer(&params_buf, 0, &st.params);
    let fx_buf = GpuState::ensure_buf(&st.device, &mut st.param_buf, 64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chroma_fx").clone();
    st.queue.write_buffer(&fx_buf, 0, &[0u8; 64]);
    let taps_buf = GpuState::ensure_buf(&st.device, &mut st.chain_taps_buf, 64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chroma_taps").clone();
    st.queue.write_buffer(&taps_buf, 0, &[0u8; 64]);
    let paper_meta_bytes: Vec<u8> = if st.paper_active && !st.paper_meta.is_empty() { st.paper_meta.clone() } else { vec![0u8; 64] };
    let paper_buf = GpuState::ensure_buf(&st.device, &mut st.paper_buf, paper_meta_bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_paper_meta").clone();
    st.queue.write_buffer(&paper_buf, 0, &paper_meta_bytes);
    let paper_lut_bytes: Vec<u8> = if st.paper_active && !st.paper_lut.is_empty() { st.paper_lut.clone() } else { vec![0u8; 64] };
    let paper_lut_buf = GpuState::ensure_buf(&st.device, &mut st.paper_lut_buf, paper_lut_bytes.len().max(64) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_paper_lut").clone();
    st.queue.write_buffer(&paper_lut_buf, 0, &paper_lut_bytes);
    let b_buf = GpuState::ensure_buf(&st.device, &mut st.chain_b_buf, 64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chroma_b").clone();
    let dslots_buf = GpuState::ensure_buf(&st.device, &mut st.chroma_dummy_slots_buf, 64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, "gpu_live_chroma_slots").clone();
    let out_size = (all_keys.len() as u64) * 4096 * 4;
    let out_buf = GpuState::ensure_buf(&st.device, &mut st.chain_out_buf, out_size.max(64), wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_out").clone();
    let stage_buf = GpuState::ensure_buf(&st.device, &mut st.chain_stage_buf, 64, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_stage").clone();
    let bg = st.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gpu_live_chroma_fast"),
        layout: &st.chain_layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&atlas.view) },
            wgpu::BindGroupEntry { binding: 2, resource: params_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: st.lut_buf.as_ref().unwrap().as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: st.curve_buf.as_ref().unwrap().as_entire_binding() },
            wgpu::BindGroupEntry { binding: 5, resource: fx_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 7, resource: st.chroma_cache_buf.as_ref().unwrap().as_entire_binding() },
            wgpu::BindGroupEntry { binding: 9, resource: job_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 10, resource: taps_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 12, resource: paper_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 13, resource: paper_lut_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 15, resource: b_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 17, resource: dslots_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 18, resource: out_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 19, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &stage_buf, offset: 0, size: wgpu::BufferSize::new(16) }) },
        ],
    });
    let mut enc = st.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_chroma_fast") });
    {
        let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("gpu_live_chroma_fast"), timestamp_writes: None });
        cp.set_pipeline(&st.chroma_fast_pipeline);
        cp.set_bind_group(0, &bg, &[0]);
        cp.dispatch_workgroups(8, 8, nt);
    }
    let blit_bg = st.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gpu_live_chain_blit"),
        layout: &st.chain_blit_layout,
        entries: &[wgpu::BindGroupEntry { binding: 20, resource: out_buf.as_entire_binding() }],
    });
    let mut all_inst: Vec<[u32; 8]> = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(targets.len());
    for v in &per_target {
        let start = all_inst.len();
        for &(idx, ox, oy) in v {
            all_inst.push(instance(idx as usize, 0, ox, oy, level));
        }
        ranges.push((start, all_inst.len() - start));
    }
    let inst_buf = if all_inst.is_empty() {
        None
    } else {
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(all_inst.as_ptr() as *const u8, all_inst.len() * 32) };
        let b = GpuState::ensure_buf(&st.device, &mut st.blit_inst_buf, bytes.len() as u64, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_blit_inst").clone();
        st.queue.write_buffer(&b, 0, bytes);
        Some(b)
    };
    if let Some(inst_buf) = inst_buf {
        for (ti, (target, _, _)) in targets.iter().enumerate() {
            let (start, count) = ranges[ti];
            if count == 0 {
                continue;
            }
            let begin = (start * 32) as u64;
            let end = ((start + count) * 32) as u64;
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gpu_live_chain_blit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.render_view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rp.set_pipeline(&st.chain_blit_pipeline);
            rp.set_bind_group(0, &blit_bg, &[]);
            rp.set_vertex_buffer(0, inst_buf.slice(begin..end));
            rp.draw(0..6, 0..count as u32);
        }
    }
    st.queue.submit(Some(enc.finish()));
    if tr {
        let tw0 = std::time::Instant::now();
        let _ = st.device.poll(wgpu::Maintain::Wait);
        let gpu_wait = tw0.elapsed().as_secs_f64() * 1000.0;
        tr_blit = tr_mark.elapsed().as_secs_f64() * 1000.0;
        eprintln!("chroma_fast trace: keys={} refreshed={} targets={} cache={:.2} base={:.2} job={:.2} submit_blit={:.2} gpu_wait={:.2} cpu_total={:.2}", nt, need_refresh.len(), targets.len(), tr_cache, tr_base, tr_job, tr_blit, gpu_wait, tr_t0.elapsed().as_secs_f64() * 1000.0);
    }
    Some(true)
}

pub(crate) fn render_live_chain(
    st: &mut GpuState,
    doc: &Document,
    stack: &[GpuOp<'_>],
    level: u32,
    targets: &[(Arc<GpuTileInner>, (i32, i32), Vec<Key>)],
    preview_uid: Option<u64>,
    preview_keys: &HashSet<Key>,
) -> bool {
    let Some(plan) = make_chain_plan(doc, stack) else { return false };
    if targets.is_empty() {
        return true;
    }
    let cs = TILE as i32 >> level;
    let mut key_index: HashMap<Key, u32> = HashMap::new();
    let mut all_keys: Vec<Key> = Vec::new();
    let mut per_target: Vec<Vec<(u32, i32, i32)>> = Vec::with_capacity(targets.len());
    for (_, dk, keys) in targets {
        let mut v = Vec::new();
        for &k in keys {
            let (ox, oy) = key_origin(k, *dk, level);
            // Keys outside the document tile grid (the reach ring spills past the canvas edge)
            // have no layer tile and no chroma_grid cell; keep them out of all_keys so the fast
            // path never indexes chroma_grid[(k.1 * tw + k.0)] out of bounds.
            if k.0 < 0 || k.1 < 0 || k.0 >= (doc.width as i32 + TILE as i32 - 1) / TILE as i32 || k.1 >= (doc.height as i32 + TILE as i32 - 1) / TILE as i32 {
                continue;
            }
            if ox < 0 || oy < 0 || ox + cs > 256 || oy + cs > 256 {
                continue;
            }
            let idx = if let Some(&i) = key_index.get(&k) {
                i
            } else {
                let i = all_keys.len() as u32;
                all_keys.push(k);
                key_index.insert(k, i);
                i
            };
            v.push((idx, ox, oy));
        }
        per_target.push(v);
    }
    if all_keys.is_empty() {
        return true;
    }
    let mut fill_copies: Vec<(Key, u32)> = Vec::new();
    let slots_all = fill_chain_slots(st, doc, &plan, &all_keys, preview_uid, preview_keys, Some(&mut fill_copies));
    let mut enc = st.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_chain_live") });
    flush_atlas_uploads(st, &mut enc);
    if let Some(atlas) = st.atlas.clone() {
        let mut copies = std::mem::take(&mut st.preview_copies);
        copies.extend(fill_copies);
        if !copies.is_empty() {
            // Плитка-сосед мог быть загружена в нескольких целях одной пачки — копируем один раз.
            copies.sort_unstable();
            copies.dedup();
            let _ = crate::gpu_tip::copy_vram_views_to_atlas(&copies, &atlas.texture, &mut enc);
        }
    }
    if encode_chain_compute(st, &plan, &all_keys, &slots_all, &mut enc, true).is_none() {
        return false;
    }
    let Some(out_buf) = st.chain_out_buf.as_ref() else { return false };
    let blit_bg = st.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gpu_live_chain_blit"),
        layout: &st.chain_blit_layout,
        entries: &[wgpu::BindGroupEntry { binding: 20, resource: out_buf.as_entire_binding() }],
    });
    let mut all_inst: Vec<[u32; 8]> = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(targets.len());
    for v in &per_target {
        let start = all_inst.len();
        for &(idx, ox, oy) in v {
            all_inst.push(instance(idx as usize, 0, ox, oy, level));
        }
        ranges.push((start, all_inst.len() - start));
    }
    let inst_buf = if all_inst.is_empty() {
        None
    } else {
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(all_inst.as_ptr() as *const u8, all_inst.len() * 32) };
        let b = GpuState::ensure_buf(&st.device, &mut st.blit_inst_buf, bytes.len() as u64, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, "gpu_live_chain_blit_inst").clone();
        st.queue.write_buffer(&b, 0, bytes);
        Some(b)
    };
    if let Some(inst_buf) = inst_buf {
        for (ti, (target, _, _)) in targets.iter().enumerate() {
            let (start, count) = ranges[ti];
            if count == 0 {
                continue;
            }
            let begin = (start * 32) as u64;
            let end = ((start + count) * 32) as u64;
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gpu_live_chain_blit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.render_view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rp.set_pipeline(&st.chain_blit_pipeline);
            rp.set_bind_group(0, &blit_bg, &[]);
            rp.set_vertex_buffer(0, inst_buf.slice(begin..end));
            rp.draw(0..6, 0..count as u32);
        }
    }
    st.queue.submit(Some(enc.finish()));
    true
}

fn render_tile_batch_chain(
    st: &mut GpuState,
    doc: &Document,
    keys: &[Key],
    stack: &[GpuOp<'_>],
    base_only: bool,
) -> Option<Vec<Vec<u8>>> {
    let _ = base_only;
    if st.pending.is_some() {
        return None;
    }
    let plan = make_chain_plan(doc, stack)?;
    if !st.ensure_atlas(doc_tile_count(doc), plan.n_res) {
        return None;
    }
    st.step();
    let empty_preview = HashSet::new();
    let slots_all = fill_chain_slots(st, doc, &plan, keys, None, &empty_preview, None);
    let mut enc = st.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_chain") });
    flush_atlas_uploads(st, &mut enc);
    encode_chain_compute(st, &plan, keys, &slots_all, &mut enc, true)?;
    let Some(out_buf) = st.chain_out_buf.as_ref() else { return None };
    let total_out = (keys.len() as u64) * 64 * 64 * 4;
    let read_buf = st.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gpu_live_chain_read"),
        size: total_out.max(64),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    enc.copy_buffer_to_buffer(out_buf, 0, &read_buf, 0, total_out);
    let sub = st.queue.submit(Some(enc.finish()));
    let slice = read_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    st.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
    if rx.recv().ok()?.ok().is_none() {
        return None;
    }
    let mut out = Vec::with_capacity(keys.len());
    {
        let data = slice.get_mapped_range();
        for i in 0..keys.len() {
            let src = i * 64 * 64 * 4;
            out.push(data[src..src + 64 * 64 * 4].to_vec());
        }
    }
    Some(out)
}
/// Пакетное сведение произвольных плиток холста на видеокарте с возвратом готовых RGBA
/// (64×64). Использует тот же шейдер и поля, что и живой показ кисти: слои, «Яркость»,
/// «Кривые», CMYK/«сетка»/«линии»/«детали», холстовая текстура «小p» (когда `base_only`
/// false — полный экранный вид, при `base_only` true — базовые плитки без холстовой
/// текстуры, как их отдаёт CPU-путь `skip_canvas_paper`). `None` — вызывающий считает CPU.
pub(crate) fn render_tile_batch(
    doc: &Document,
    keys: &[Key],
    adjust: Option<&HashMap<u64, paint_core::adjust::Adjust>>,
    base_only: bool,
) -> Option<Vec<Vec<u8>>> {
    with_state(|st| render_tile_batch_state(st, doc, keys, adjust, base_only)).flatten()
}

fn render_tile_batch_state(
    st: &mut GpuState,
    doc: &Document,
    keys: &[Key],
    adjust: Option<&HashMap<u64, paint_core::adjust::Adjust>>,
    base_only: bool,
) -> Option<Vec<Vec<u8>>> {
    if keys.is_empty() {
        return Some(Vec::new());
    }
    let (bg, stack, isolate) = doc.gpu_stack_with(adjust)?;
    if stack_needs_chain(&stack, (doc.width as i32, doc.height as i32)) {
        let paper_fx = if base_only { None } else { doc.canvas_paper_fx() };
        let stack_adjust = doc.has_adjust_layer();
        let post = if base_only { (0u32, [0.0f32; 4], [0.0f32; 4]) } else { doc.gpu_live_post(stack_adjust) };
        let resources = atlas_resources(&stack);
        if st.pending.is_some() {
            return None;
        }
        if !st.ensure_atlas(doc_tile_count(doc), resources) {
            return None;
        }
        st.step();
        st.set_params(bg, &stack, isolate, (doc.width as i32, doc.height as i32), paper_fx.as_ref(), post);
        return render_tile_batch_chain(st, doc, keys, &stack, base_only);
    }
    let paper_fx = if base_only { None } else { doc.canvas_paper_fx() };
    let stack_adjust = doc.has_adjust_layer();
    let post = if base_only { (0u32, [0.0f32; 4], [0.0f32; 4]) } else { doc.gpu_live_post(stack_adjust) };
    {
        if st.pending.is_some() {
            return None;
        }
        let resources = atlas_resources(&stack);
        if !st.ensure_atlas(doc_tile_count(doc), resources) {
            return None;
        }
        st.step();
        st.set_params(bg, &stack, isolate, (doc.width as i32, doc.height as i32), paper_fx.as_ref(), post);

        let mut entries: Vec<[u32; 8]> = Vec::new();
        let mut la_keys: Vec<Key> = Vec::new();
        let mut la_slots: Vec<Vec<u32>> = Vec::new();
        let mut la_map: HashMap<Key, u32> = HashMap::new();
        let mut det_keys: Vec<Key> = Vec::new();
        let mut det_slots: Vec<Vec<u32>> = Vec::new();
        let mut det_map: HashMap<Key, u32> = HashMap::new();
        let mut instances: Vec<[u32; 8]> = Vec::new();
        let mut targets: Vec<Arc<GpuTileInner>> = Vec::new();
        let mut passes: Vec<(Arc<GpuTileInner>, usize, usize)> = Vec::new();
        for chunk in keys.chunks(16) {
            let texture = st.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gpu_live_batch"),
                size: wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let render_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let target = Arc::new(GpuTileInner { texture, render_view });
            let inst_start = instances.len();
            for (j, &k) in chunk.iter().enumerate() {
                let start = entries.len();
                for (si, op) in stack.iter().enumerate() {
                    let Some(adj) = op_adj(op) else { continue };
                    let mask = st.ensure_mask(adj.uid, k, adj.mask);
                    let (kx, ky) = (k.0 as u32, k.1 as u32);
                    let mode = adj.mode;
                    let opb = adj.opacity.to_bits();
                    match op {
                        GpuOp::Layer(l, lmode, loper) => {
                            if let Some(slot) = st.ensure_tile(l.uid, k, l.pixels.tiles.get(&k)) {
                                entries.push([slot, *lmode, loper.to_bits(), 0, kx, ky, mask, 0]);
                            }
                        }
                        GpuOp::Brightness { .. } => {
                            entries.push([u32::MAX, mode, opb, bc_slot_of(&stack, si), kx, ky, mask, param_base_of(&stack, si)]);
                        }
                        GpuOp::Curves { .. } => {
                            entries.push([u32::MAX - 1, mode, opb, curves_slot_of(&stack, si), kx, ky, mask, 0]);
                        }
                        GpuOp::Cmyk(..) => {
                            let base = param_base_of(&stack, si);
                            entries.push([u32::MAX - 2, mode, opb, base, kx, ky, mask, 0]);
                        }
                        GpuOp::Halftone(..) => {
                            let base = param_base_of(&stack, si);
                            entries.push([u32::MAX - 3, mode, opb, base, kx, ky, mask, 0]);
                        }
                        GpuOp::LineArt(..) => {
                            let idx = if let Some(&i) = la_map.get(&k) {
                                i
                            } else {
                                let slots = below_slots_for_key(st, &stack, si, k, (doc.width as i32, doc.height as i32), None, &HashSet::new());
                                let i = la_keys.len() as u32;
                                la_keys.push(k);
                                la_slots.push(slots);
                                la_map.insert(k, i);
                                i
                            };
                            entries.push([u32::MAX - 4, mode, opb, idx, kx, ky, mask, 0]);
                        }
                        GpuOp::Details(..) => {
                            let idx = if let Some(&i) = det_map.get(&k) {
                                i
                            } else {
                                let slots = below_slots_for_key(st, &stack, si, k, (doc.width as i32, doc.height as i32), None, &HashSet::new());
                                let i = det_keys.len() as u32;
                                det_keys.push(k);
                                det_slots.push(slots);
                                det_map.insert(k, i);
                                i
                            };
                            let base = param_base_of(&stack, si);
                            entries.push([u32::MAX - 5, mode, opb, idx, kx, ky, mask, base]);
                        }
                        GpuOp::Point { .. } => {
                            let base = param_base_of(&stack, si);
                            entries.push([u32::MAX - 7, mode, opb, base, kx, ky, mask, 0]);
                        }
                        paint_core::document::GpuOp::Chroma { .. } => {}
                        GpuOp::ClipGroup { .. } => {}
                    }
                }
                if entries.len() == start {
                    // Пустая плитка: нужна хотя бы координатная запись, иначе шашка/«小p»
                    // прочитают ключ (0,0) у неинициализированного e0. Запись ничего не рисует.
                    entries.push([TAG_NOOP, 0, 0, 0, k.0 as u32, k.1 as u32, 0, 0]);
                }
                let count = entries.len() - start;
                let ox = (j as i32 % 4) * 64;
                let oy = (j as i32 / 4) * 64;
                instances.push(instance(start, count, ox, oy, 0));
            }
            let count = instances.len() - inst_start;
            if count > 0 {
                passes.push((target.clone(), inst_start, count));
                targets.push(target);
            }
        }
        if targets.is_empty() {
            return None;
        }
        st.set_lineart_keys(la_keys, la_slots);
        st.set_details_keys(det_keys, det_slots);
        st.set_preview_copies(Vec::new());
        if !st.submit(entries, instances, passes) {
            return None;
        }
        let mut enc = st.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_batch") });
        st.prepare(&mut enc);
        let _ = st.queue.submit(Some(enc.finish()));
        let stride = 256usize * 4;
        let group_bytes = stride * 256;
        let buf = st.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_live_batch_read"),
            size: (group_bytes * targets.len()) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc2 = st.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_batch_copy") });
        for (g, t) in targets.iter().enumerate() {
            enc2.copy_texture_to_buffer(
                wgpu::ImageCopyTexture { texture: &t.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::ImageCopyBuffer {
                    buffer: &buf,
                    layout: wgpu::ImageDataLayout { offset: (g * group_bytes) as u64, bytes_per_row: Some(stride as u32), rows_per_image: Some(256) },
                },
                wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            );
        }
        let sub = st.queue.submit(Some(enc2.finish()));
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        st.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
        if rx.recv().ok()?.ok().is_none() {
            return None;
        }
        let mut out = vec![Vec::new(); keys.len()];
        {
            let data = slice.get_mapped_range();
            for (g, chunk) in keys.chunks(16).enumerate() {
                for (j, _) in chunk.iter().enumerate() {
                    let sx = (j % 4) * 64;
                    let sy = (j / 4) * 64;
                    let mut px = vec![0u8; 64 * 64 * 4];
                    for row in 0..64usize {
                        let src = g * group_bytes + (sy + row) * stride + sx * 4;
                        let dst = row * 64 * 4;
                        px[dst..dst + 64 * 4].copy_from_slice(&data[src..src + 64 * 4]);
                    }
                    out[g * 16 + j] = px;
                }
            }
        }
        Some(out)
    }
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

    fn build_doc_details(det: Details) -> Document {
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
        let mut l = Layer::new("details");
        l.adjust = Some(Adjust::Details(det));
        doc.layers.push(l);
        doc
    }

    fn build_doc_layers(n: usize, cmyk: Option<CmykScreen>, half: Option<Halftone>, line: Option<LineArt>) -> Document {
        let mut doc = Document::new(128, 128);
        doc.layers.clear();
        for i in 0..n.max(1) {
            let mut b = paint_base(i);
            b.opacity = match i % 4 { 1 => 0.78, 2 => 0.55, 3 => 0.9, _ => 1.0 };
            doc.layers.push(b);
        }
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

    fn paint_base(idx: usize) -> Layer {
        let mut base = Layer::new("paint");
        let mut px = vec![[0u16; 4]; 128 * 128];
        for y in 0..128 {
            for x in 0..128 {
                let inside = x >= 18 && x < 112 && y >= 22 && y < 106;
                let c = if inside {
                    let t = x as f32 / 127.0;
                    let s = (y as f32 / 127.0 * 6.0).sin() * 0.5 + 0.5;
                    let k = idx as f32 * 0.13;
                    [0.15 + 0.7 * t * (1.0 - k), 0.2 + 0.6 * s * (1.0 - 0.5 * k), 0.8 - 0.55 * t + k * 0.2, 1.0]
                } else {
                    [1.0, 1.0, 1.0, 1.0]
                };
                px[y * 128 + x] = if inside { from_f32(c) } else { [0, 0, 0, 0] };
            }
            let _ = idx;
        }
        base.pixels.write_rect(0, 0, 128, 128, &px);
        base
    }

    fn tile_of<'a>(doc: &'a Document, uid: u64, k: Key) -> Option<&'a paint_core::tile::Tile<[u16; 4]>> {
        doc.layers.iter().find(|l| l.uid == uid).and_then(|l| l.pixels.tiles.get(&k))
    }

    /// Сравнить показ стопки, посчитанный вычислителем на GPU, с эталоном CPU по всей
    /// площади четырёх плиток (128×128), включая полупрозрачные края.
    fn check_display(d: &Arc<wgpu::Device>, q: &Arc<wgpu::Queue>, doc: &Document, label: &str) {
        let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        let resources = atlas_resources(&stack);
        assert!(st.ensure_atlas(4, resources));
        st.step();
        let paper = doc.canvas_paper_fx();
        let post = doc.gpu_live_post(doc.has_adjust_layer());
        st.set_params(bg, &stack, isolate, (doc.width as i32, doc.height as i32), paper.as_ref(), post);
        let keys = [(0, 0), (1, 0), (0, 1), (1, 1)];
        for (si, op) in stack.iter().enumerate() {
            if let GpuOp::Layer(l, _, _) = op {
                for k in keys {
                    st.ensure_tile(l.uid, k, tile_of(doc, l.uid, k));
                }
            }
            let _ = si;
        }
        let mut entries: Vec<[u32; 8]> = Vec::new();
        let mut instances: Vec<[u32; 8]> = Vec::new();
        let mut passes = Vec::new();
        let mut targets = Vec::new();
        let mut la_keys = Vec::new();
        let mut la_slots: Vec<Vec<u32>> = Vec::new();
        let mut det_keys = Vec::new();
        let mut det_slots: Vec<Vec<u32>> = Vec::new();
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        for k in keys {
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            let inner = tex.inner();
            let start = entries.len();
            for (si, op) in stack.iter().enumerate() {
                match op {
                    GpuOp::Layer(l, m, o) => {
                        let slot = st.ensure_tile(l.uid, k, tile_of(doc, l.uid, k));
                        if let Some(slot) = slot {
                            entries.push([slot, *m, o.to_bits(), 0, k.0 as u32, k.1 as u32, u32::MAX, 0]);
                        }
                    }
                    GpuOp::LineArt(..) => {
                        let below_uids: Vec<u64> = stack[..si].iter().filter_map(|o| match o {
                            GpuOp::Layer(l, _, _) => Some(l.uid),
                            _ => None,
                        }).collect();
                        let mut slots: Vec<u32> = Vec::with_capacity(9 * below_uids.len());
                        for l_uid in below_uids {
                            for dy in -1..=1i32 {
                                for dx in -1..=1i32 {
                                    let nk = (k.0 + dx, k.1 + dy);
                                    slots.push(st.slots.get(&(l_uid, nk)).map(|s| s.slot).unwrap_or(u32::MAX));
                                }
                            }
                        }
                        let idx = la_keys.len() as u32;
                        la_keys.push(k);
                        la_slots.push(slots);
                        entries.push([TAG_LINEART, 0, 1.0f32.to_bits(), idx, k.0 as u32, k.1 as u32, u32::MAX, 0]);
                    }
                    GpuOp::Details(..) => {
                        let below_uids: Vec<u64> = stack[..si].iter().filter_map(|o| match o {
                            GpuOp::Layer(l, _, _) => Some(l.uid),
                            _ => None,
                        }).collect();
                        let mut slots: Vec<u32> = Vec::with_capacity(9 * below_uids.len());
                        for l_uid in below_uids {
                            for dy in -1..=1i32 {
                                for dx in -1..=1i32 {
                                    let nk = (k.0 + dx, k.1 + dy);
                                    slots.push(st.slots.get(&(l_uid, nk)).map(|s| s.slot).unwrap_or(u32::MAX));
                                }
                            }
                        }
                        let idx = det_keys.len() as u32;
                        det_keys.push(k);
                        det_slots.push(slots);
                        entries.push([TAG_DETAILS, 0, 1.0f32.to_bits(), idx, k.0 as u32, k.1 as u32, u32::MAX, param_base_of(&stack, si)]);
                    }
                    _ => {
                        if let Some(e) = op_entry(&mut st, &stack, si, op, None, k) {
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
        st.set_details_keys(det_keys, det_slots);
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

    /// Поле «Деталей» при > LA_CHUNK грязных плитках должно считаться в том же encoder
    /// кадра ПОСЛЕ заливки плиток слоя в атлас (а не отдельным queue.submit раньше неё).
    #[test]
    fn details_chunked_staged_upload_matches_cpu() {
        let Some((d, q)) = device() else { return };
        let det = Details { sharpness: 35.0, clarity: 30.0, dehaze: 15.0, structure: 25.0, center: 20.0, emboss: 65.0 };
        let (n, size) = (17i32, 1088usize);
        let mut doc = Document::new(size as u32, size as u32);
        doc.layers.clear();
        let mut base = Layer::new("paint");
        let mut px = vec![[0u16; 4]; size * size];
        for y in 0..size {
            for x in 0..size {
                let u = x as f32 / size as f32;
                let v = y as f32 / size as f32;
                let wave = ((u * 31.0 + v * 17.0).sin() * 0.5 + 0.5) * 0.7 + 0.15;
                let stripe = if ((x / 19 + y / 23) % 3) == 0 { 0.25 } else { 0.85 };
                px[y * size + x] = from_f32([0.12 + 0.75 * u, 0.18 + 0.55 * wave, 0.85 - 0.6 * v, 0.6 + 0.4 * stripe]);
            }
        }
        base.pixels.write_rect(0, 0, size, size, &px);
        doc.layers.push(base);
        let mut l = Layer::new("details");
        l.adjust = Some(Adjust::Details(det));
        doc.layers.push(l);
        let base_uid = doc.layers[0].uid;
        let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        assert!(st.ensure_atlas(doc_tile_count(&doc), atlas_resources(&stack)));
        st.step();
        let paper = doc.canvas_paper_fx();
        let post = doc.gpu_live_post(doc.has_adjust_layer());
        st.set_params(bg, &stack, isolate, (size as i32, size as i32), paper.as_ref(), post);
        let mut keys = Vec::new();
        for ty in 0..n {
            for tx in 0..n {
                keys.push((tx, ty));
            }
        }
        assert!(keys.len() > LA_CHUNK);
        // Плитки меняются в этом же кадре: они уходят в атлас отложенной записью
        // (upload_staging -> encoder), а не немедленным write_texture.
        for &k in &keys {
            st.force_tile(base_uid, k, tile_of(&doc, base_uid, k));
        }
        let si_det = stack.iter().position(|op| matches!(op, GpuOp::Details(..))).expect("details op");
        let mut det_keys = Vec::new();
        let mut det_slots = Vec::new();
        for &k in &keys {
            let slots = below_slots_for_key(&mut st, &stack, si_det, k, (size as i32, size as i32), None, &std::collections::HashSet::new());
            if k.0 > 0 && k.1 > 0 && k.0 < n - 1 && k.1 < n - 1 {
                assert_eq!(slots.iter().filter(|&&s| s == u32::MAX).count(), 0, "neighbor slot missing for {k:?}");
            }
            det_keys.push(k);
            det_slots.push(slots);
        }
        let sample = [(0, 0), (8, 8), (16, 16), (3, 12)];
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let mut entries: Vec<[u32; 8]> = Vec::new();
        let mut instances: Vec<[u32; 8]> = Vec::new();
        let mut passes = Vec::new();
        let mut targets = Vec::new();
        for &k in &sample {
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            let inner = tex.inner();
            let start = entries.len();
            for (si, op) in stack.iter().enumerate() {
                match op {
                    GpuOp::Layer(l, m, o) => {
                        let slot = st.ensure_tile(l.uid, k, tile_of(&doc, l.uid, k)).expect("layer slot");
                        entries.push([slot, *m, o.to_bits(), 0, k.0 as u32, k.1 as u32, u32::MAX, 0]);
                    }
                    GpuOp::Details(..) => {
                        let idx = det_keys.iter().position(|x| *x == k).unwrap() as u32;
                        entries.push([TAG_DETAILS, 0, 1.0f32.to_bits(), idx, k.0 as u32, k.1 as u32, u32::MAX, param_base_of(&stack, si)]);
                    }
                    _ => {}
                }
            }
            let count = entries.len() - start;
            instances.push(instance(start, count, 0, 0, 0));
            passes.push((inner, instances.len() - 1, 1));
            targets.push(tex);
        }
        st.set_lineart_keys(Vec::new(), Vec::new());
        st.set_details_keys(det_keys, det_slots);
        st.set_preview_copies(Vec::new());
        assert!(st.submit(entries, instances, passes));
        let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_details_chunk_test") });
        st.prepare(&mut enc);
        let sub = q.submit([enc.finish()]);
        d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
        let dr = doc.display_render();
        let mut worst = 0i32;
        let mut bad = 0usize;
        for (i, k) in sample.iter().enumerate() {
            let want = doc.render_tile_with(*k, &dr);
            let buf = d.create_buffer(&wgpu::BufferDescriptor { label: Some("read_details_chunk"), size: 256 * 256 * 4, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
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
                        worst = worst.max(diff);
                        if diff > 8 {
                            bad += 1;
                        }
                    }
                }
            }
            drop(data);
            buf.unmap();
        }
        eprintln!("details_chunked_staged_upload: worst={worst} bad(>8)={bad}");
        assert_eq!(bad, 0, "chunked Details read stale atlas: worst={worst}");
    }

    fn la(t: f32, blend: LineArtBlend, color: [u8; 3]) -> LineArt {
        LineArt { thickness: t, blend, color, ..Default::default() }
    }

    #[test]
    fn print_adjust_stack_matches_cpu_display() {
        let Some((d, q)) = device() else { return };
        // Прозрачный canvas (как у всех SSSP): шахматка под слоями без корректировок.
        let mut d0 = build_doc(None, None, None);
        d0.background = None;
        d0.bg_code = 0;
        check_display(&d, &q, &d0, "transparent_plain");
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
        // Несколько слоёв под «линиями» (раньше GPU-показ это не поддерживал, и пластика
        // с правками уходила на медленный CPU-путь).
        check_display(
            &d, &q,
            &build_doc_layers(4, Some(CmykScreen::default()), Some(Halftone::default()), Some(la(9.0, LineArtBlend::Multiply, [0, 0, 0]))),
            "4layers_cmyk_half_la9",
        );
        check_display(&d, &q, &build_doc_layers(3, None, None, Some(la(6.0, LineArtBlend::Screen, [12, 80, 190]))), "3layers_la6_screen");
        check_display(&d, &q, &build_doc_layers(2, Some(CmykScreen::default()), None, None), "2layers_cmyk");
    }

    #[test]
    fn print_details_matches_cpu_display() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        for (det, name) in [
            (Details { sharpness: 40.0, clarity: 30.0, dehaze: 20.0, structure: 35.0, center: 25.0, emboss: 60.0 }, "details_all_pos"),
            (Details { sharpness: 80.0, clarity: -50.0, dehaze: -30.0, structure: 60.0, center: -40.0, emboss: -75.0 }, "details_neg"),
            (Details { sharpness: 0.0, clarity: 15.0, dehaze: 0.0, structure: 10.0, center: 0.0, emboss: 0.0 }, "details_default"),
        ] {
            check_display(&d, &q, &build_doc_details(det), name);
        }
    }

    #[test]
    fn print_details_paper_matches_cpu_display() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        for (original, transparent) in [(false, false), (true, false), (false, true), (true, true)] {
            let name = format!("details_paper_{}_t{}", if original { "rgb" } else { "mono" }, transparent as u8);
            let mut doc = build_doc_details(Details { sharpness: 30.0, clarity: 25.0, dehaze: 10.0, structure: 20.0, center: 15.0, emboss: 0.0 });
            if transparent {
                doc.background = None;
                doc.bg_code = 0;
            }
            let gray: Vec<u8> = (0..32 * 32).map(|i| ((i * 37 + i / 32 * 11) % 256) as u8).collect();
            let rgb: Option<Vec<[u8; 3]>> = if original {
                Some((0..32 * 32).map(|i| {
                    let x = i % 32;
                    let y = i / 32;
                    [((x * 7 + y * 3) % 256) as u8, ((x * 5 + y * 13) % 256) as u8, ((x * 17 + y * 2) % 256) as u8]
                }).collect())
            } else { None };
            let tex = std::sync::Arc::new(paint_core::paper::PaperTexture { width: 32, height: 32, gray, rgb });
            let mut pcurve = paint_core::paper::default_curve();
            pcurve.master[1].output = 0.22;
            pcurve.master[2].output = 0.72;
            pcurve.per_channel[0][1].output = 0.18;
            pcurve.per_channel[2][2].output = 0.78;
            doc.canvas_paper = Some(paint_core::paper::Paper {
                name: "test".into(),
                enabled: true,
                strength: 100,
                scale: 85,
                flag: 0,
                texture: Some(tex),
                rotation: 13.0,
                tex_color: if original { paint_core::paper::TexColorMode::Original } else { paint_core::paper::TexColorMode::Mono },
                color_mode: paint_core::paper::PaperColorMode::XiaoP,
                curve: pcurve,
            });
            let mut ccurve = paint_core::paper::default_curve();
            ccurve.master[1].output = 0.30;
            ccurve.master[2].output = 0.68;
            let mut cl = Layer::new("curves");
            cl.adjust = Some(Adjust::Curves(ccurve));
            let at = doc.layers.iter().position(|l| matches!(l.adjust, Some(Adjust::Details(_)))).unwrap_or(doc.layers.len());
            doc.layers.insert(at, cl);
            let mut bl = Layer::new("brightness");
            bl.adjust = Some(Adjust::BrightnessContrast(paint_core::filters::BrightnessContrast { brightness: 12, contrast: 18, depth: 0 }));
            let at2 = doc.layers.iter().position(|l| matches!(l.adjust, Some(Adjust::Details(_)))).unwrap_or(doc.layers.len());
            doc.layers.insert(at2, bl);
            check_display(&d, &q, &doc, &name);
        }
    }

    #[test]
    fn point_adjustments_match_cpu_display() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        use paint_core::adjust::{ColorBalance, ColorBalanceZone, Stop};
        use paint_core::blend::BlendMode;
        use paint_core::filters::{BrightnessContrast, HueSaturation, Levels};
        let add = |doc: &mut Document, adj: Adjust, opacity: f32, mode: BlendMode| {
            let mut l = Layer::new("adj");
            l.adjust = Some(adj);
            l.opacity = opacity;
            l.mode = mode;
            doc.layers.push(l);
        };
        let cases: Vec<(Adjust, &str)> = vec![
            (Adjust::Levels(Levels { in_black: 18, in_white: 232, gamma: 1.35, out_black: 10, out_white: 245 }), "levels"),
            (Adjust::HueSaturation(HueSaturation { hue: 35, saturation: 25, luminance: 10, colorize: false }), "huesat"),
            (Adjust::HueSaturation(HueSaturation { hue: -70, saturation: -35, luminance: -12, colorize: false }), "huesat_neg"),
            (Adjust::HueSaturation(HueSaturation { hue: 120, saturation: 40, luminance: -10, colorize: true }), "huesat_colorize"),
            (
                Adjust::GradientMap(vec![
                    Stop { at: 0.0, color: [12, 20, 90] },
                    Stop { at: 0.4, color: [220, 90, 30] },
                    Stop { at: 0.75, color: [250, 235, 180] },
                    Stop { at: 1.0, color: [255, 255, 255] },
                ]),
                "gradient_map",
            ),
            (Adjust::Invert, "invert"),
            (Adjust::Posterize(5), "posterize"),
            (Adjust::Threshold(128), "threshold"),
            (Adjust::BrightnessContrast(BrightnessContrast { brightness: 22, contrast: -18, depth: 35 }), "bc_depth_pos"),
            (Adjust::BrightnessContrast(BrightnessContrast { brightness: -25, contrast: 30, depth: -40 }), "bc_depth_neg"),
            (Adjust::ColorBalance(ColorBalance { shadows: ColorBalanceZone { cyan_red: 25, magenta_green: -15, yellow_blue: 10 }, midtones: ColorBalanceZone { cyan_red: -10, magenta_green: 20, yellow_blue: -15 }, highlights: ColorBalanceZone { cyan_red: 12, magenta_green: -8, yellow_blue: 18 }, preserve_luminosity: true, tolerance: 0 }), "color_balance"),
            (Adjust::ColorBalance(ColorBalance { shadows: ColorBalanceZone { cyan_red: -25, magenta_green: 15, yellow_blue: -10 }, midtones: ColorBalanceZone { cyan_red: 10, magenta_green: -20, yellow_blue: 15 }, highlights: ColorBalanceZone { cyan_red: -12, magenta_green: 8, yellow_blue: -18 }, preserve_luminosity: false, tolerance: 0 }), "color_balance_nopres"),
        ];
        for (adj, name) in &cases {
            let mut doc = build_doc(None, None, None);
            add(&mut doc, adj.clone(), 1.0, BlendMode::Normal);
            check_display(&d, &q, &doc, name);
        }
        // Непрозрачность и режим наложения точечной коррекции: общий путь adjust_into.
        let mut doc = build_doc(None, None, None);
        add(&mut doc, Adjust::Levels(Levels { in_black: 20, in_white: 220, gamma: 1.4, out_black: 5, out_white: 250 }), 0.6, BlendMode::Multiply);
        add(&mut doc, Adjust::HueSaturation(HueSaturation { hue: 25, saturation: 30, luminance: 5, colorize: false }), 0.45, BlendMode::Screen);
        check_display(&d, &q, &doc, "point_opacity_mode");
        // Точечная коррекция под/над «Деталями» и «Линиями»: поле соседних плиток должно её учитывать.
        let det = Details { sharpness: 30.0, clarity: 25.0, dehaze: 10.0, structure: 20.0, center: 15.0, emboss: 0.0 };
        let mut doc = build_doc_details(det);
        let mut l = Layer::new("levels_below_details");
        l.adjust = Some(Adjust::Levels(Levels { in_black: 16, in_white: 240, gamma: 1.3, out_black: 8, out_white: 248 }));
        doc.layers.insert(1, l);
        check_display(&d, &q, &doc, "point_below_details");
        let mut doc = build_doc_details(det);
        add(&mut doc, Adjust::Invert, 0.8, BlendMode::Normal);
        check_display(&d, &q, &doc, "point_above_details");
        let mut doc = build_doc(None, None, Some(la(9.0, LineArtBlend::Multiply, [0, 0, 0])));
        let mut l = Layer::new("huesat_below_la");
        l.adjust = Some(Adjust::HueSaturation(HueSaturation { hue: 40, saturation: 20, luminance: 8, colorize: false }));
        doc.layers.insert(1, l);
        check_display(&d, &q, &doc, "point_below_la");
        let mut doc = build_doc(None, None, Some(la(9.0, LineArtBlend::Multiply, [0, 0, 0])));
        add(&mut doc, Adjust::Posterize(4), 0.7, BlendMode::Overlay);
        check_display(&d, &q, &doc, "point_above_la");
        // Прозрачный холст SSSP: точечные коррекции не должны тонировать шашку/пустое место.
        let mut doc = build_doc(None, None, None);
        doc.background = None;
        doc.bg_code = 0;
        add(&mut doc, Adjust::Levels(Levels { in_black: 30, in_white: 210, gamma: 1.5, out_black: 0, out_white: 255 }), 1.0, BlendMode::Normal);
        add(&mut doc, Adjust::ColorBalance(ColorBalance { shadows: ColorBalanceZone { cyan_red: 20, magenta_green: 0, yellow_blue: 15 }, midtones: ColorBalanceZone { cyan_red: 5, magenta_green: 10, yellow_blue: -5 }, highlights: ColorBalanceZone { cyan_red: 0, magenta_green: -5, yellow_blue: 10 }, preserve_luminosity: true, tolerance: 0 }), 0.8, BlendMode::Normal);
        check_display(&d, &q, &doc, "point_transparent");
    }

    #[test]
    fn batch_render_matches_cpu_tiles() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        let make_paper = |doc: &mut Document| {
            let gray: Vec<u8> = (0..32 * 32).map(|i| ((i * 37 + i / 32 * 11) % 256) as u8).collect();
            let tex = Arc::new(paint_core::paper::PaperTexture { width: 32, height: 32, gray, rgb: None });
            let mut c = paint_core::paper::default_curve();
            c.master[1].output = 0.22;
            c.master[2].output = 0.72;
            doc.canvas_paper = Some(paint_core::paper::Paper {
                name: "test".into(),
                enabled: true,
                strength: 100,
                scale: 85,
                flag: 0,
                texture: Some(tex),
                rotation: 13.0,
                tex_color: paint_core::paper::TexColorMode::Mono,
                color_mode: paint_core::paper::PaperColorMode::XiaoP,
                curve: c,
            });
        };
        for (name, paper, transparent, base_only, print3) in [
            ("paper_base_t", true, true, true, false),
            ("paper_full_t", true, true, false, false),
            ("details_opaque", false, false, false, false),
            ("print3_base_o", true, false, true, true),
        ] {
            let mut doc = if print3 {
                build_doc_layers(2, Some(CmykScreen::default()), Some(Halftone::default()), Some(la(9.0, LineArtBlend::Multiply, [0, 0, 0])))
            } else {
                build_doc_details(Details { sharpness: 30.0, clarity: 25.0, dehaze: 10.0, structure: 20.0, center: 15.0, emboss: 0.0 })
            };
            if transparent {
                doc.background = None;
                doc.bg_code = 0;
            }
            if paper {
                make_paper(&mut doc);
            }
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
            let keys4 = [(0, 0), (1, 0), (0, 1), (1, 1)];
            // 20 ключей = две группы по 16/4: проверяем и упаковку нескольких целей.
            let keys: Vec<Key> = (0..5).flat_map(|_| keys4).collect();
            let got = render_tile_batch_state(&mut st, &doc, &keys, None, base_only).expect("batch render");
            assert_eq!(got.len(), keys.len());
            let mut dr = doc.display_render();
            dr.skip_canvas_paper = base_only;
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for (i, k) in keys.iter().enumerate() {
                let want = doc.render_tile_with(*k, &dr);
                assert_eq!(got[i].len(), want.len());
                for (p, (&g, &w)) in got[i].iter().zip(want.iter()).enumerate() {
                    let diff = (g as i32 - w as i32).abs();
                    if diff > worst {
                        worst = diff;
                    }
                    if diff > 8 {
                        bad += 1;
                        if first.is_none() {
                            first = Some((*k, p / 4, (p / 4) % 64, p % 4, g, w));
                        }
                    }
                }
            }
            eprintln!("batch {name}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "{name} differs from CPU: worst={worst} first={first:?}");
        }
    }

    #[test]
    fn chain_adjustments_match_cpu_tiles() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        use paint_core::adjust::ChromaticAberration;
        use paint_core::blend::BlendMode;
        use paint_core::filters::Levels;
        let run = |doc: &Document, base_only: bool, name: &str| {
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
            let keys: Vec<Key> = vec![(0, 0), (1, 0), (0, 1), (1, 1), (0, 0), (1, 1)];
            let got = render_tile_batch_state(&mut st, doc, &keys, None, base_only).expect("chain render");
            assert_eq!(got.len(), keys.len());
            let mut dr = doc.display_render();
            dr.skip_canvas_paper = base_only;
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for (i, k) in keys.iter().enumerate() {
                let want = doc.render_tile_with(*k, &dr);
                assert_eq!(got[i].len(), want.len());
                for (p, (&g, &w)) in got[i].iter().zip(want.iter()).enumerate() {
                    let diff = (g as i32 - w as i32).abs();
                    if diff > worst { worst = diff; }
                    if diff > 8 {
                        bad += 1;
                        if first.is_none() {
                            first = Some((*k, p / 4, (p / 4) % 64, p % 4, g, w));
                        }
                    }
                }
            }
            eprintln!("chain {name}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "{name} differs from CPU: worst={worst} first={first:?}");
        };
        let mk_chroma = |doc: &mut Document, ca: ChromaticAberration, op: f32, mode: BlendMode| {
            let mut l = Layer::new("chroma");
            l.adjust = Some(Adjust::ChromaticAberration(ca));
            l.opacity = op;
            l.mode = mode;
            doc.layers.push(l);
        };
        let det = Details { sharpness: 30.0, clarity: 25.0, dehaze: 10.0, structure: 20.0, center: 15.0, emboss: 65.0 };
        let mut doc = build_doc_details(det);
        mk_chroma(&mut doc, ChromaticAberration::default(), 1.0, BlendMode::Normal);
        run(&doc, false, "chroma_only");
        let mut doc = build_doc_details(det);
        mk_chroma(&mut doc, ChromaticAberration { strength: 65.0, edge_sharpen: 40.0, angle: 23.0, corner_boost: 90.0, dynamic_blur: 35.0 }, 1.0, BlendMode::Normal);
        run(&doc, true, "details_chroma_advanced");
        let mut doc = build_doc_details(det);
        let mut lev = Layer::new("levels_below");
        lev.adjust = Some(Adjust::Levels(Levels { in_black: 16, in_white: 240, gamma: 1.3, out_black: 8, out_white: 248 }));
        doc.layers.insert(1, lev);
        mk_chroma(&mut doc, ChromaticAberration { strength: 50.0, edge_sharpen: 20.0, angle: -18.0, corner_boost: 60.0, dynamic_blur: 15.0 }, 1.0, BlendMode::Normal);
        let mut top = Layer::new("huesat_top");
        top.adjust = Some(Adjust::HueSaturation(paint_core::filters::HueSaturation { hue: 30, saturation: 20, luminance: 5, colorize: false }));
        top.opacity = 0.7;
        top.mode = BlendMode::Screen;
        doc.layers.push(top);
        run(&doc, false, "levels_details_chroma_top");
        let mut doc = build_doc_details(det);
        let mut ccurve = paint_core::paper::default_curve();
        ccurve.master[1].output = 0.30;
        ccurve.master[2].output = 0.68;
        let mut cl = Layer::new("curves");
        cl.adjust = Some(Adjust::Curves(ccurve));
        doc.layers.push(cl);
        run(&doc, false, "details_chroma_curves");
        let mut doc = build_doc_details(det);
        doc.background = None;
        doc.bg_code = 0;
        mk_chroma(&mut doc, ChromaticAberration { strength: 40.0, edge_sharpen: 15.0, angle: 12.0, corner_boost: 90.0, dynamic_blur: 10.0 }, 0.65, BlendMode::Multiply);
        run(&doc, true, "transparent_chroma_mode_opacity");
    }

    #[test]
    fn clip_group_matches_cpu_tiles() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        use paint_core::adjust::ChromaticAberration;
        use paint_core::blend::BlendMode;
        use paint_core::layer::LayerMask;
        use paint_core::tile::MaskMap;
        fn fit(v: f32) -> f32 { v.clamp(0.0, 1.0) }
        let keys: Vec<Key> = vec![(0, 0), (1, 0), (0, 1), (1, 1)];
        let run = |doc: &Document, name: &str| {
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
            let got = render_tile_batch_state(&mut st, doc, &keys, None, false).expect("gpu render");
            assert_eq!(got.len(), keys.len());
            let dr = doc.display_render();
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for (i, k) in keys.iter().enumerate() {
                let want = doc.render_tile_with(*k, &dr);
                for (p, (&g, &w)) in got[i].iter().zip(want.iter()).enumerate() {
                    let diff = (g as i32 - w as i32).abs();
                    if diff > worst { worst = diff; }
                    if diff > 8 {
                        bad += 1;
                        if first.is_none() { first = Some((*k, p / 4, (p / 4) % 64, p % 4, g, w)); }
                    }
                }
            }
            eprintln!("clip {name}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "{name} differs from CPU: worst={worst} first={first:?}");
        };
        let mk_mask = |seed: i32| -> LayerMask {
            let mut m = MaskMap::new();
            for y in 0..128 {
                for x in 0..128 {
                    let v: u16 = match ((x / 13 + y / 17 + seed).rem_euclid(7)) {
                        0 => 0,
                        1 => 3000,
                        2 => 6500,
                        3 => 10000,
                        4 => 12000,
                        5 => 14500,
                        _ => 16384,
                    };
                    m.set(x, y, v);
                }
            }
            LayerMask { hide: m, flags: [1, 1, 1, 0] }
        };
        let mk_layer = |name: &str, kind: u32| -> Layer {
            let mut l = Layer::new(name);
            let mut px = vec![[0u16; 4]; 128 * 128];
            for y in 0..128i32 {
                for x in 0..128i32 {
                    let fx = x as f32 / 127.0;
                    let fy = y as f32 / 127.0;
                    let p = match kind {
                        0 => {
                            let inside = x >= 20 && x < 108 && y >= 16 && y < 112;
                            let hole = (x - 64).pow(2) + (y - 64).pow(2) < 24 * 24;
                            if inside && !hole { Some([0.15 + 0.55 * fx, 0.35 + 0.4 * fy, 0.15 + 0.3 * fx, 0.82]) } else { None }
                        }
                        1 => {
                            if ((x + y) % 96) < 52 { Some([0.9, 0.25 + 0.6 * fx, 0.2 + 0.5 * fy, 0.7]) } else { None }
                        }
                        2 => {
                            let d = ((x - 88) as f32).hypot(y as f32 - 48.0);
                            if d < 38.0 { Some([0.1 + 0.2 * fit(fx), 0.75, 0.85, 1.0]) } else { None }
                        }
                        _ => {
                            if x > 30 && x < 90 && y > 40 && y < 100 { Some([0.2, 0.3, 0.8, 0.75]) } else { None }
                        }
                    };
                    if let Some(c) = p { px[(y * 128 + x) as usize] = from_f32([c[0], c[1], c[2], c[3]]); }
                }
            }
            l.pixels.write_rect(0, 0, 128, 128, &px);
            l
        };

        let mut fdoc = build_doc(None, None, None);
        let mut folder = Layer::new("pass_folder");
        folder.pass_through = true;
        folder.mode = BlendMode::Multiply;
        folder.children = Some(vec![mk_layer("folder_child", 1)]);
        let mut hidden_clip = mk_layer("folder_hidden_clip", 1);
        hidden_clip.clipping = true;
        hidden_clip.visible = false;
        fdoc.layers.push(folder);
        fdoc.layers.push(hidden_clip);
        assert!(fdoc.gpu_stack_with(None).is_none(), "folder with attached clipping (even hidden) must stay on CPU path");

        let mut doc = build_doc(None, None, None);
        let mut b = mk_layer("clip_base", 0);
        b.mode = BlendMode::Multiply;
        b.opacity = 0.85;
        b.mask = Some(mk_mask(1));
        doc.layers.push(b);
        let mut c1 = mk_layer("clip1", 1);
        c1.clipping = true;
        c1.mode = BlendMode::Screen;
        c1.opacity = 0.65;
        c1.mask = Some(mk_mask(2));
        doc.layers.push(c1);
        let mut c2 = mk_layer("clip2", 2);
        c2.clipping = true;
        c2.mode = BlendMode::Overlay;
        c2.opacity = 0.8;
        doc.layers.push(c2);
        let mut c3 = mk_layer("clip_hidden", 1);
        c3.clipping = true;
        c3.visible = false;
        doc.layers.push(c3);
        let mut c4 = mk_layer("clip_zero_op", 2);
        c4.clipping = true;
        c4.opacity = 0.0;
        doc.layers.push(c4);
        let top = mk_layer("top", 3);
        doc.layers.push(top);
        {
            let (_, st, _) = doc.gpu_stack_with(None).expect("stack");
            assert!(st.iter().any(|op| matches!(op, GpuOp::ClipGroup { clips, .. } if clips.len() == 2)), "expected ClipGroup with 2 effective clips");
        }
        run(&doc, "modes_masks_visible_opacity");

        // 1b) Цветной фон + режимы базы/обтравки: ClipGroup не должен включать изоляцию коррекций.
        let mut doc = build_doc(None, None, None);
        doc.set_background(0x2f, [40, 90, 180]);
        let mut b = mk_layer("clip_base_colored_bg", 0);
        b.mode = BlendMode::Screen;
        b.opacity = 0.9;
        doc.layers.push(b);
        let mut c1 = mk_layer("clip_colored_bg", 1);
        c1.clipping = true;
        c1.mode = BlendMode::Multiply;
        c1.opacity = 0.8;
        doc.layers.push(c1);
        run(&doc, "colored_bg_no_isolate");

        let mut doc = build_doc(None, None, None);
        doc.layers.clear();
        doc.background = None;
        doc.bg_code = 0;
        let mut b = mk_layer("clip_base", 0);
        b.opacity = 0.75;
        doc.layers.push(b);
        let mut c1 = mk_layer("clip1", 1);
        c1.clipping = true;
        c1.mode = BlendMode::Normal;
        doc.layers.push(c1);
        let mut c2 = mk_layer("clip2", 2);
        c2.clipping = true;
        c2.mode = BlendMode::Screen;
        c2.opacity = 0.9;
        doc.layers.push(c2);
        run(&doc, "transparent_bg");

        let mut doc = build_doc(None, None, None);
        let mut b = mk_layer("clip_base_hidden", 0);
        b.visible = false;
        doc.layers.push(b);
        let mut c1 = mk_layer("clip_under_hidden", 1);
        c1.clipping = true;
        doc.layers.push(c1);
        {
            let (_, st, _) = doc.gpu_stack_with(None).expect("stack");
            assert!(!st.iter().any(|op| matches!(op, GpuOp::ClipGroup { .. })), "hidden base must drop group");
        }
        run(&doc, "hidden_base");

        let mut doc = build_doc(None, None, None);
        let b = mk_layer("clip_base_plain", 0);
        doc.layers.push(b);
        let mut c1 = mk_layer("clip_hidden_only", 1);
        c1.clipping = true;
        c1.visible = false;
        doc.layers.push(c1);
        {
            let (_, st, _) = doc.gpu_stack_with(None).expect("stack");
            assert!(!st.iter().any(|op| matches!(op, GpuOp::ClipGroup { .. })));
        }
        run(&doc, "no_effective_clips");

        let det = Details { sharpness: 30.0, clarity: 25.0, dehaze: 10.0, structure: 20.0, center: 15.0, emboss: 0.0 };
        let mut doc = build_doc_details(det);
        let mut b = mk_layer("clip_base_chain", 0);
        b.mask = Some(mk_mask(3));
        doc.layers.push(b);
        let mut c1 = mk_layer("clip_chain", 1);
        c1.clipping = true;
        c1.mode = BlendMode::Multiply;
        c1.opacity = 0.8;
        c1.mask = Some(mk_mask(4));
        doc.layers.push(c1);
        let mut ch = Layer::new("chroma_above_clip");
        ch.adjust = Some(Adjust::ChromaticAberration(ChromaticAberration { strength: 55.0, edge_sharpen: 30.0, angle: 21.0, corner_boost: 80.0, dynamic_blur: 20.0 }));
        ch.opacity = 0.9;
        doc.layers.push(ch);
        run(&doc, "clip_under_details_chroma");
    }

    #[test]
    fn layer_binary_overlay_and_normal_folder_match_cpu() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        use paint_core::blend::BlendMode;
        use paint_core::effects::Effect;
        use paint_core::layer::LayerMask;
        use paint_core::style::{Paint as SPaint, Styles};
        use paint_core::tile::MaskMap;
        let keys: Vec<Key> = vec![(0, 0), (1, 0), (0, 1), (1, 1)];
        let run = |doc: &Document, name: &str| {
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
            let got = render_tile_batch_state(&mut st, doc, &keys, None, false).expect("gpu render");
            let dr = doc.display_render();
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for (i, k) in keys.iter().enumerate() {
                let want = doc.render_tile_with(*k, &dr);
                for (p, (&g, &w)) in got[i].iter().zip(want.iter()).enumerate() {
                    let diff = (g as i32 - w as i32).abs();
                    if diff > worst { worst = diff; }
                    if diff > 8 {
                        bad += 1;
                        if first.is_none() { first = Some((*k, p / 4, (p / 4) % 64, p % 4, g, w)); }
                    }
                }
            }
            eprintln!("fx {name}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "{name} differs from CPU: worst={worst} first={first:?}");
        };
        let mk_mask = |seed: i32| -> LayerMask {
            let mut m = MaskMap::new();
            for y in 0..128 {
                for x in 0..128 {
                    let v: u16 = match ((x / 11 + y / 13 + seed).rem_euclid(8)) {
                        0 => 0, 1 => 2500, 2 => 6000, 3 => 9000, 4 => 11000, 5 => 13000, 6 => 15000, _ => 16384,
                    };
                    m.set(x, y, v);
                }
            }
            LayerMask { hide: m, flags: [1, 1, 1, 0] }
        };
        let mk_layer = |name: &str, seed: u32| -> Layer {
            let mut l = Layer::new(name);
            let mut px = vec![[0u16; 4]; 128 * 128];
            for y in 0..128i32 {
                for x in 0..128i32 {
                    let inside = ((x / 23 + y / 19 + seed as i32) % 5) != 0;
                    if inside {
                        let fx = x as f32 / 127.0;
                        let fy = y as f32 / 127.0;
                        let c = match seed % 3 {
                            0 => [0.2 + 0.6 * fx, 0.3 + 0.4 * fy, 0.15 + 0.5 * fx, 0.65],
                            1 => [0.85, 0.2 + 0.6 * fy, 0.1 + 0.3 * fx, 0.55],
                            _ => [0.15 + 0.4 * fx, 0.8, 0.25 + 0.4 * fy, 0.8],
                        };
                        px[(y * 128 + x) as usize] = from_f32(c);
                    }
                }
            }
            l.pixels.write_rect(0, 0, 128, 128, &px);
            l
        };
        let overlay = |r: u8, g: u8, b: u8, op: u8| Styles {
            overlay: Some(SPaint { color: [r, g, b], opacity: op }),
            ..Default::default()
        };

        // 1) Обычные слои: Binary + наложение цвета + маска + режим.
        let mut doc = build_doc(None, None, None);
        let mut l1 = mk_layer("binary", 0);
        l1.effect = Some(Effect::Binary { threshold: 42, rest: 0 });
        l1.opacity = 0.85;
        l1.mode = BlendMode::Screen;
        l1.mask = Some(mk_mask(1));
        doc.layers.push(l1);
        let mut l2 = mk_layer("overlay", 1);
        l2.styles = Some(Box::new(overlay(240, 60, 30, 65)));
        l2.opacity = 0.9;
        doc.layers.push(l2);
        let mut l3 = mk_layer("both", 2);
        l3.effect = Some(Effect::Binary { threshold: 55, rest: 0 });
        l3.styles = Some(Box::new(overlay(20, 200, 255, 50)));
        l3.mask = Some(mk_mask(2));
        doc.layers.push(l3);
        {
            let (_, st, _) = doc.gpu_stack_with(None).expect("stack");
            assert!(stack_needs_chain(&st, (128, 128)), "Binary/overlay must force chain");
            assert!(st.len() >= 4);
        }
        run(&doc, "layer_binary_overlay");

        // 2) ClipGroup: Binary и наложение цвета у базы и Binary у слоя обтравки.
        let mut doc = build_doc(None, None, None);
        let mut b = mk_layer("clip_base_fx", 0);
        b.effect = Some(Effect::Binary { threshold: 38, rest: 0 });
        b.styles = Some(Box::new(overlay(30, 120, 240, 70)));
        b.mode = BlendMode::Screen;
        b.opacity = 0.85;
        doc.layers.push(b);
        let mut c1 = mk_layer("clip_fx", 1);
        c1.clipping = true;
        c1.effect = Some(Effect::Binary { threshold: 48, rest: 0 });
        c1.mode = BlendMode::Multiply;
        c1.opacity = 0.8;
        c1.mask = Some(mk_mask(3));
        doc.layers.push(c1);
        let mut c2 = mk_layer("clip_plain", 2);
        c2.clipping = true;
        c2.mode = BlendMode::Overlay;
        c2.opacity = 0.7;
        doc.layers.push(c2);
        {
            let (_, st, _) = doc.gpu_stack_with(None).expect("stack");
            assert!(st.iter().any(|op| matches!(op, GpuOp::ClipGroup { clips, .. } if clips.len() == 2)));
        }
        run(&doc, "clipgroup_binary_overlay");

        // 3) Изолированная обычная папка 100% Normal: сплющивание эквивалентно CPU.
        let mut doc = build_doc(None, None, None);
        let mut child1 = mk_layer("fold_c1", 0);
        child1.effect = Some(Effect::Binary { threshold: 45, rest: 0 });
        child1.styles = Some(Box::new(overlay(220, 140, 40, 60)));
        child1.opacity = 0.8;
        child1.mask = Some(mk_mask(4));
        let mut child2 = mk_layer("fold_c2", 1);
        child2.opacity = 0.65;
        let mut nested = Layer::new("nested_folder");
        nested.children = Some(vec![child2]);
        nested.mode = BlendMode::Normal;
        nested.opacity = 1.0;
        let mut folder = Layer::new("normal_folder");
        folder.children = Some(vec![child1, nested]);
        folder.mode = BlendMode::Normal;
        folder.opacity = 1.0;
        doc.layers.push(folder);
        {
            let (_, st, _) = doc.gpu_stack_with(None).expect("flattened stack");
            assert!(st.iter().filter(|op| matches!(op, GpuOp::Layer(..))).count() >= 2);
        }
        run(&doc, "normal_folder_flatten");

        // 3b) Папка с двумя дочерними слоями не-Normal не сплющивается — консервативный CPU-путь.
        let mut doc = build_doc(None, None, None);
        let mut bad_child = mk_layer("fold_bad", 2);
        bad_child.mode = BlendMode::Multiply;
        let other_child = mk_layer("fold_other", 1);
        let mut folder = Layer::new("non_normal_folder");
        folder.children = Some(vec![bad_child, other_child]);
        folder.mode = BlendMode::Normal;
        folder.opacity = 1.0;
        doc.layers.push(folder);
        assert!(doc.gpu_stack_with(None).is_none(), "folder with several non-Normal/mixed children must fall back");

        // 4) Прозрачный фон с Binary + overlay.
        let mut doc = build_doc(None, None, None);
        doc.layers.clear();
        doc.background = None;
        doc.bg_code = 0;
        let mut b = mk_layer("transp_base", 0);
        b.effect = Some(Effect::Binary { threshold: 50, rest: 0 });
        b.styles = Some(Box::new(overlay(255, 255, 255, 80)));
        doc.layers.push(b);
        let mut c = mk_layer("transp_clip", 1);
        c.clipping = true;
        c.effect = Some(Effect::Binary { threshold: 35, rest: 0 });
        doc.layers.push(c);
        run(&doc, "transparent_binary_overlay");
    }

    #[test]
    fn fringe_effect_matches_cpu_tiles() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        use paint_core::blend::BlendMode;
        use paint_core::effects::Effect;
        use paint_core::layer::LayerMask;
        use paint_core::style::{Paint as SPaint, Styles};
        use paint_core::tile::MaskMap;
        let keys: Vec<Key> = vec![(0, 0), (1, 0), (0, 1), (1, 1)];
        let run = |doc: &Document, name: &str| {
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
            let got = render_tile_batch_state(&mut st, doc, &keys, None, false).expect("gpu render");
            let dr = doc.display_render();
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for (i, k) in keys.iter().enumerate() {
                let want = doc.render_tile_with(*k, &dr);
                for (p, (&g, &w)) in got[i].iter().zip(want.iter()).enumerate() {
                    let diff = (g as i32 - w as i32).abs();
                    if diff > worst { worst = diff; }
                    if diff > 8 {
                        bad += 1;
                        if first.is_none() { first = Some((*k, p / 4, (p / 4) % 64, p % 4, g, w)); }
                    }
                }
            }
            eprintln!("fringe {name}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "{name} differs from CPU: worst={worst} first={first:?}");
        };
        let mk_mask = |seed: i32| -> LayerMask {
            let mut m = MaskMap::new();
            for y in 0..128 {
                for x in 0..128 {
                    let v: u16 = match ((x / 13 + y / 17 + seed).rem_euclid(7)) {
                        0 => 0, 1 => 3000, 2 => 7000, 3 => 10000, 4 => 13000, 5 => 15000, _ => 16384,
                    };
                    m.set(x, y, v);
                }
            }
            LayerMask { hide: m, flags: [1, 1, 1, 0] }
        };
        let mk_layer = |name: &str, seed: u32| -> Layer {
            let mut l = Layer::new(name);
            let mut px = vec![[0u16; 4]; 128 * 128];
            for y in 0..128i32 {
                for x in 0..128i32 {
                    let inside = ((x / 17 + y / 15 + seed as i32) % 4) != 0;
                    if inside {
                        let fx = x as f32 / 127.0;
                        let fy = y as f32 / 127.0;
                        let c = match seed % 3 {
                            0 => [0.2 + 0.6 * fx, 0.3 + 0.4 * fy, 0.15 + 0.5 * fx, 0.6],
                            1 => [0.8, 0.2 + 0.6 * fy, 0.1 + 0.3 * fx, 0.55],
                            _ => [0.15 + 0.4 * fx, 0.75, 0.2 + 0.4 * fy, 0.8],
                        };
                        px[(y * 128 + x) as usize] = from_f32(c);
                    }
                }
            }
            l.pixels.write_rect(0, 0, 128, 128, &px);
            l
        };
        let overlay = |r: u8, g: u8, b: u8, op: u8| Styles {
            overlay: Some(SPaint { color: [r, g, b], opacity: op }),
            ..Default::default()
        };

        // 1) Обычный слой: «Кайма» + маска + режим + наложение цвета.
        for (code, tag) in [0u8, 1, 2, 3, 4].into_iter().enumerate() {
            let tag = [b"norm", b"vivd", b"deep", b"mult", b"ver1"][code];
            let mut doc = build_doc(None, None, None);
            doc.effect_color = *tag;
            let mut l = mk_layer("fringe", code as u32);
            l.effect = Some(Effect::Fringe { kind: *b"watr", width: 7, strength: 55 });
            l.mask = Some(mk_mask(1));
            l.mode = BlendMode::Screen;
            l.opacity = 0.85;
            l.styles = Some(Box::new(overlay(220, 100, 40, 35)));
            doc.layers.push(l);
            {
                let (_, st, _) = doc.gpu_stack_with(None).expect("stack");
                assert!(stack_needs_chain(&st, (128, 128)), "Fringe must force chain");
                assert!(st.iter().any(|op| matches!(op, GpuOp::Layer(..))));
            }
            run(&doc, &format!("layer_fx{code}_{}", tag[0] as char));
        }

        // 2) ClipGroup: «Кайма» у базы и у слоя обтравки (в т.ч. с маской) + Binary.
        let mut doc = build_doc(None, None, None);
        doc.effect_color = *b"deep";
        let mut b = mk_layer("clip_base_fringe", 1);
        b.effect = Some(Effect::Fringe { kind: *b"watr", width: 9, strength: 50 });
        b.styles = Some(Box::new(overlay(60, 180, 250, 55)));
        b.mode = BlendMode::Screen;
        b.opacity = 0.85;
        b.mask = Some(mk_mask(2));
        doc.layers.push(b);
        let mut c1 = mk_layer("clip_fringe", 2);
        c1.clipping = true;
        c1.effect = Some(Effect::Fringe { kind: *b"watr", width: 5, strength: 65 });
        c1.mode = BlendMode::Multiply;
        c1.opacity = 0.8;
        c1.mask = Some(mk_mask(3));
        doc.layers.push(c1);
        let mut c2 = mk_layer("clip_bin", 0);
        c2.clipping = true;
        c2.effect = Some(Effect::Binary { threshold: 40, rest: 0 });
        c2.mode = BlendMode::Overlay;
        c2.opacity = 0.7;
        doc.layers.push(c2);
        {
            let (_, st, _) = doc.gpu_stack_with(None).expect("clip stack");
            assert!(st.iter().any(|op| matches!(op, GpuOp::ClipGroup { .. })));
        }
        run(&doc, "clipgroup_fringe_binary");

        // 3) Изолированная Normal 100% папка с «Каймой» у дочернего слоя.
        let mut doc = build_doc(None, None, None);
        let mut child = mk_layer("fold_fringe", 2);
        child.effect = Some(Effect::Fringe { kind: *b"watr", width: 6, strength: 45 });
        let mut folder = Layer::new("folder_fringe");
        folder.children = Some(vec![child]);
        folder.mode = BlendMode::Normal;
        folder.opacity = 1.0;
        doc.layers.push(folder);
        run(&doc, "normal_folder_fringe");

        // 3b) Изолированная папка с одним дочерним слоем: режим/прозрачность папки переносятся
        // на слой, маска/эффект ребёнка сохраняются (ребёнок не-Normal над прозрачной базой).
        let mut doc = build_doc(None, None, None);
        let mut child = mk_layer("single_child", 1);
        child.mode = BlendMode::Multiply;
        child.opacity = 0.7;
        child.mask = Some(mk_mask(4));
        child.effect = Some(Effect::Fringe { kind: *b"watr", width: 5, strength: 40 });
        let mut folder = Layer::new("single_folder");
        folder.children = Some(vec![child]);
        folder.mode = BlendMode::Screen;
        folder.opacity = 0.65;
        doc.layers.push(folder);
        run(&doc, "single_child_folder_mode_opacity");

        // 4) Обновление плитки после коммита штриха: зеркало сырых альф в атласе должно обновиться.
        let mut doc = build_doc(None, None, None);
        let mut l = mk_layer("fringe_commit", 1);
        l.effect = Some(Effect::Fringe { kind: *b"watr", width: 8, strength: 60 });
        l.mode = BlendMode::Screen;
        l.opacity = 0.9;
        let uid = l.uid;
        doc.layers.push(l);
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        let _ = render_tile_batch_state(&mut st, &doc, &keys, None, false).expect("first render");
        // Меняем содержимое всех четырёх плиток и коммитим их через force_tile.
        let mut px = vec![[0u16; 4]; 128 * 128];
        for y in 0..128i32 {
            for x in 0..128i32 {
                if ((x / 9 + y / 7) % 3) != 0 {
                    px[(y * 128 + x) as usize] = from_f32([0.1, 0.7 + 0.2 * y as f32 / 127.0, 0.85, 0.75]);
                }
            }
        }
        {
            let last = doc.layers.last_mut().unwrap();
            last.pixels.write_rect(0, 0, 128, 128, &px);
        }
        for &k in &keys {
            let tile = doc.layers[doc.layers.len() - 1].pixels.tiles.get(&k).cloned();
            st.force_tile(uid, k, tile.as_ref());
        }
        let got = render_tile_batch_state(&mut st, &doc, &keys, None, false).expect("second render");
        let dr = doc.display_render();
        let mut bad = 0usize;
        for (i, k) in keys.iter().enumerate() {
            let want = doc.render_tile_with(*k, &dr);
            for (&g, &w) in got[i].iter().zip(want.iter()) {
                if (g as i32 - w as i32).abs() > 8 {
                    bad += 1;
                }
            }
        }
        eprintln!("fringe committed_update: bad(>8)={bad}");
        assert_eq!(bad, 0, "committed tile update must refresh fringe raw atoms");

        // 5) Замер: максимальная ширина/сила на 4 плитках, прогретый стейт.
        let mut doc = build_doc(None, None, None);
        let mut l = mk_layer("fringe_max", 0);
        l.effect = Some(Effect::Fringe { kind: *b"watr", width: 15, strength: 100 });
        let uid = l.uid;
        doc.layers.push(l);
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        let _ = render_tile_batch_state(&mut st, &doc, &keys, None, false).expect("warm");
        let t0 = std::time::Instant::now();
        let n = 20;
        for _ in 0..n {
            let _ = render_tile_batch_state(&mut st, &doc, &keys, None, false).expect("timed");
        }
        let per_tile = t0.elapsed().as_secs_f64() * 1000.0 / (n as f64 * keys.len() as f64);
        let ct0 = std::time::Instant::now();
        let dr = doc.display_render();
        for &k in &keys {
            let _ = doc.render_tile_with(k, &dr);
        }
        let cpu_per_tile = ct0.elapsed().as_secs_f64() * 1000.0 / keys.len() as f64;
        eprintln!("fringe max width15: gpu={per_tile:.3} ms/tile cpu={cpu_per_tile:.3} ms/tile uid={uid}");
        assert!(per_tile < 16.7, "fringe GPU live too slow: {per_tile} ms/tile");
    }

    #[test]
    fn new_gpu_stages_masks_and_modes_match_cpu() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        use paint_core::adjust::ChromaticAberration;
        use paint_core::blend::BlendMode;
        use paint_core::layer::LayerMask;
        use paint_core::tile::MaskMap;
        use paint_core::filters::Levels;
        let run = |doc: &Document, keys: &[Key], name: &str| {
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
            let got = render_tile_batch_state(&mut st, doc, keys, None, false).expect("gpu render");
            assert_eq!(got.len(), keys.len());
            let dr = doc.display_render();
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for (i, k) in keys.iter().enumerate() {
                let want = doc.render_tile_with(*k, &dr);
                for (p, (&g, &w)) in got[i].iter().zip(want.iter()).enumerate() {
                    let diff = (g as i32 - w as i32).abs();
                    if diff > worst { worst = diff; }
                    if diff > 8 {
                        bad += 1;
                        if first.is_none() { first = Some((*k, p / 4, (p / 4) % 64, p % 4, g, w)); }
                    }
                }
            }
            eprintln!("stages {name}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "{name} differs from CPU: worst={worst} first={first:?}");
        };
        let mk_mask = |seed: i32| -> LayerMask {
            let mut m = MaskMap::new();
            for y in 0..128 {
                for x in 0..128 {
                    let v: u16 = match ((x / 16 + y / 16 + seed).rem_euclid(5)) {
                        0 => 0,
                        1 => 4096,
                        2 => 9000,
                        3 => 14000,
                        _ => 16384,
                    };
                    m.set(x, y, v);
                }
            }
            LayerMask { hide: m, flags: [1, 1, 1, 0] }
        };
        let mut set_mask = |l: &mut Layer, seed: i32, mode: BlendMode, op: f32| {
            l.mask = Some(mk_mask(seed));
            l.mode = mode;
            l.opacity = op;
        };
        let keys = [(0, 0), (1, 0), (0, 1), (1, 1)];
        let det = Details { sharpness: 30.0, clarity: 25.0, dehaze: 10.0, structure: 20.0, center: 15.0, emboss: 0.0 };

        // 1) Одиночный проход: Curves/Point с маской, режимом и непрозрачностью + маска слоя.
        let mut doc = build_doc(None, None, None);
        set_mask(&mut doc.layers[0], 1, BlendMode::Normal, 1.0);
        let mut cl = Layer::new("curves");
        let mut ccurve = paint_core::paper::default_curve();
        ccurve.master[1].output = 0.30;
        ccurve.master[2].output = 0.68;
        ccurve.per_channel[0][1].output = 0.25;
        ccurve.per_channel[2][2].output = 0.75;
        cl.adjust = Some(Adjust::Curves(ccurve));
        set_mask(&mut cl, 2, BlendMode::Multiply, 0.65);
        doc.layers.push(cl);
        let mut pl = Layer::new("levels");
        pl.adjust = Some(Adjust::Levels(Levels { in_black: 16, in_white: 238, gamma: 1.4f64, out_black: 8, out_white: 248 }));
        set_mask(&mut pl, 3, BlendMode::Screen, 0.55);
        doc.layers.push(pl);
        run(&doc, &keys, "single_curves_point_masks_modes");

        // 2) Одиночный проход Details с маской/режимом + маскированный Curves под ним.
        let mut doc = build_doc_details(det);
        set_mask(&mut doc.layers[0], 4, BlendMode::Normal, 1.0);
        let mut cl = Layer::new("curves_below");
        cl.adjust = Some(Adjust::Curves(paint_core::paper::default_curve()));
        set_mask(&mut cl, 5, BlendMode::Overlay, 0.7);
        doc.layers.insert(1, cl);
        let di = doc.layers.iter().position(|l| l.adjust.is_some()).unwrap();
        let mut dl = doc.layers.remove(di);
        set_mask(&mut dl, 6, BlendMode::SoftLight, 0.8);
        doc.layers.push(dl);
        run(&doc, &keys, "single_details_mask_mode_below_mask");

        // 3) Одиночный проход CMYK+Halftone(+mask/mode/opacity).
        let mut doc = build_doc(Some(CmykScreen::default()), Some(Halftone::default()), None);
        set_mask(&mut doc.layers[0], 7, BlendMode::Normal, 1.0);
        let ci = doc.layers.iter().position(|l| matches!(l.adjust, Some(Adjust::CmykScreenPrint(_)))).unwrap();
        set_mask(&mut doc.layers[ci], 8, BlendMode::Multiply, 0.75);
        let hi = doc.layers.iter().position(|l| matches!(l.adjust, Some(Adjust::Halftone(_)))).unwrap();
        set_mask(&mut doc.layers[hi], 9, BlendMode::Screen, 0.65);
        run(&doc, &keys, "single_cmyk_halftone_masks_modes");

        // 4) Цепочка: слои+CMYK+Halftone+Details+LineArt, маски/режимы на всех уровнях.
        let mut doc = build_doc_layers(2, Some(CmykScreen::default()), Some(Halftone::default()), None);
        set_mask(&mut doc.layers[0], 10, BlendMode::Normal, 1.0);
        doc.layers[1].opacity = 0.78;
        let ci = doc.layers.iter().position(|l| matches!(l.adjust, Some(Adjust::CmykScreenPrint(_)))).unwrap();
        set_mask(&mut doc.layers[ci], 11, BlendMode::Multiply, 0.8);
        let hi = doc.layers.iter().position(|l| matches!(l.adjust, Some(Adjust::Halftone(_)))).unwrap();
        set_mask(&mut doc.layers[hi], 12, BlendMode::Screen, 0.7);
        let mut dl = Layer::new("details");
        dl.adjust = Some(Adjust::Details(det));
        set_mask(&mut dl, 13, BlendMode::SoftLight, 0.85);
        doc.layers.push(dl);
        let mut ll = Layer::new("lineart");
        ll.adjust = Some(Adjust::LineArt(la(9.0, LineArtBlend::Multiply, [10, 20, 30])));
        set_mask(&mut ll, 14, BlendMode::Multiply, 0.75);
        doc.layers.push(ll);
        run(&doc, &keys, "chain_full_details_lineart_masks_modes");

        // 5) Цепочка из двух LineArt разной толщины (разные ядра и taps).
        let mut doc = build_doc(None, None, Some(la(7.0, LineArtBlend::Normal, [0, 0, 0])));
        let mut l2 = Layer::new("lineart2");
        l2.adjust = Some(Adjust::LineArt(la(13.0, LineArtBlend::Screen, [80, 20, 40])));
        l2.opacity = 0.8;
        l2.mode = BlendMode::Multiply;
        doc.layers.push(l2);
        run(&doc, &keys, "chain_two_linearts");

        // 6) Большой запас (>64 px): max Chroma + Details + LineArt, динамическая сетка соседей.
        let mut doc = build_doc_details(det);
        let mut ch = Layer::new("chroma_max");
        ch.adjust = Some(Adjust::ChromaticAberration(ChromaticAberration {
            strength: 100.0,
            edge_sharpen: 100.0,
            angle: 27.0,
            corner_boost: 500.0,
            dynamic_blur: 100.0,
        }));
        ch.opacity = 0.9;
        ch.mode = BlendMode::Normal;
        doc.layers.push(ch);
        let mut ll = Layer::new("lineart");
        ll.adjust = Some(Adjust::LineArt(la(10.0, LineArtBlend::Multiply, [0, 0, 0])));
        ll.opacity = 0.8;
        doc.layers.push(ll);
        run(&doc, &keys, "chain_big_margin_chroma_details_lineart");
    }

    #[test]
    fn live_chain_lod_matches_cpu_display() {
        let Some((d, q)) = device() else { return };
        use paint_core::adjust::{ChromaticAberration, Details, LineArt, LineArtBlend};
        use paint_core::layer::Layer;
        use paint_core::pixel::from_f32;
        let mut doc = Document::new(512, 512);
        doc.layers.clear();
        let mut base = Layer::new("paint");
        let mut px = vec![[0u16; 4]; 512 * 512];
        for y in 0..512 {
            for x in 0..512 {
                let inside = x >= 40 && x < 470 && y >= 50 && y < 450;
                let c = if inside {
                    let t = x as f32 / 511.0;
                    let s = (y as f32 / 511.0 * 9.0).sin() * 0.5 + 0.5;
                    [0.12 + 0.7 * t, 0.18 + 0.6 * s, 0.82 - 0.55 * t, 1.0]
                } else {
                    [1.0, 1.0, 1.0, 1.0]
                };
                px[y * 512 + x] = if inside { from_f32(c) } else { [0, 0, 0, 0] };
            }
        }
        base.pixels.write_rect(0, 0, 512, 512, &px);
        doc.layers.push(base);
        // Группа обтравки в цепочке: проверяем и LOD-показ цепочки с ClipGroup.
        let mut cb = Layer::new("clip_base");
        for y in 0..512 {
            for x in 0..512 {
                let inside = x >= 120 && x < 390 && y >= 90 && y < 420;
                let c = [0.25 + 0.5 * (x as f32 / 511.0), 0.45, 0.3 + 0.4 * (y as f32 / 511.0), 0.8];
                px[y * 512 + x] = if inside { from_f32(c) } else { [0, 0, 0, 0] };
            }
        }
        cb.pixels.write_rect(0, 0, 512, 512, &px);
        cb.mode = paint_core::blend::BlendMode::Multiply;
        cb.opacity = 0.85;
        doc.layers.push(cb);
        let mut cc = Layer::new("clip_layer");
        for y in 0..512 {
            for x in 0..512 {
                let inside = ((x as f32 - 256.0).hypot(y as f32 - 256.0) < 190.0) && ((x / 24 + y / 31) % 3 != 0);
                let c = [0.9, 0.3 + 0.5 * (y as f32 / 511.0), 0.55, 0.75];
                px[y * 512 + x] = if inside { from_f32(c) } else { [0, 0, 0, 0] };
            }
        }
        cc.pixels.write_rect(0, 0, 512, 512, &px);
        cc.clipping = true;
        cc.mode = paint_core::blend::BlendMode::Screen;
        cc.opacity = 0.7;
        doc.layers.push(cc);
        let mut det = Layer::new("details");
        det.adjust = Some(Adjust::Details(Details { sharpness: 30.0, clarity: 25.0, dehaze: 10.0, structure: 20.0, center: 15.0, emboss: 0.0 }));
        doc.layers.push(det);
        let mut line_layer = Layer::new("lineart");
        line_layer.adjust = Some(Adjust::LineArt(super::tests::la(9.0, LineArtBlend::Normal, [0, 0, 0])));
        doc.layers.push(line_layer);
        let mut ca = Layer::new("chroma");
        ca.adjust = Some(Adjust::ChromaticAberration(ChromaticAberration { strength: 45.0, edge_sharpen: 20.0, angle: 15.0, corner_boost: 40.0, dynamic_blur: 10.0 }));
        doc.layers.push(ca);
        let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
        assert!(stack_needs_chain(&stack, (512, 512)));
        let paper = doc.canvas_paper_fx();
        let post = doc.gpu_live_post(true);
        let dr = doc.display_render();
        for level in [0u32, 1u32] {
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
            let resources = atlas_resources(&stack);
            assert!(st.ensure_atlas(doc_tile_count(&doc), resources));
            st.step();
            st.set_params(bg, &stack, isolate, (512, 512), paper.as_ref(), post);
            let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            let inner = tex.inner();
            let per = (4usize << level) as i32;
            let dk = (0i32, 0i32);
            let keys: Vec<Key> = (0..per).flat_map(|j| (0..per).map(move |i| (dk.0 * per + i, dk.1 * per + j))).collect();
            let targets = vec![(inner.clone(), dk, keys.clone())];
            assert!(render_live_chain(&mut st, &doc, &stack, level, &targets, None, &HashSet::new()));
            let buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live_chain_read"),
                size: 256 * 256 * 4,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.copy_texture_to_buffer(
                wgpu::ImageCopyTexture { texture: &inner.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(256) } },
                wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            );
            let sub = q.submit([enc.finish()]);
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            assert!(rx.recv().ok().and_then(|r| r.ok()).is_some(), "map read");
            let mut want = vec![[255u8; 3]; 256 * 256];
            let cs = (64usize >> level) as i32;
            for &k in &keys {
                let full = doc.render_tile_with(k, &dr);
                let block = crate::decode_tile_level(&full, level);
                let ox = (k.0 - dk.0 * per) * cs;
                let oy = (k.1 - dk.1 * per) * cs;
                for y in 0..cs as usize {
                    for x in 0..cs as usize {
                        let c = block[y * cs as usize + x];
                        want[((oy as usize + y) * 256 + ox as usize + x)] = [c.r(), c.g(), c.b()];
                    }
                }
            }
            let data = slice.get_mapped_range();
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for y in 0..256usize {
                for x in 0..256usize {
                    let i = (y * 256 + x) * 4;
                    let g = [data[i], data[i + 1], data[i + 2]];
                    let w = want[y * 256 + x];
                    for c in 0..3 {
                        let diff = (g[c] as i32 - w[c] as i32).abs();
                        if diff > worst { worst = diff; }
                        if diff > 8 {
                            bad += 1;
                            if first.is_none() { first = Some((level, x, y, c, g[c], w[c])); }
                        }
                    }
                }
            }
            eprintln!("live_chain level={level}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "level {level} differs: worst={worst} first={first:?}");
        }
    }

    #[test]
    fn chroma_fast_live_matches_cpu_and_refreshes_cache() {
        let Some((d, q)) = device() else { return };
        use paint_core::adjust::ChromaticAberration;
        use paint_core::layer::Layer;
        use paint_core::pixel::from_f32;
        let mut doc = Document::new(512, 512);
        doc.layers.clear();
        let mut base = Layer::new("paint");
        let mut px = vec![[0u16; 4]; 512 * 512];
        for y in 0..512 {
            for x in 0..512 {
                let inside = x >= 40 && x < 470 && y >= 50 && y < 450;
                let c = if inside {
                    let t = x as f32 / 511.0;
                    let s = (y as f32 / 511.0 * 9.0).sin() * 0.5 + 0.5;
                    [0.12 + 0.7 * t, 0.18 + 0.6 * s, 0.82 - 0.55 * t, 1.0]
                } else {
                    [1.0, 1.0, 1.0, 1.0]
                };
                px[y * 512 + x] = if inside { from_f32(c) } else { [0, 0, 0, 0] };
            }
        }
        base.pixels.write_rect(0, 0, 512, 512, &px);
        doc.layers.push(base);
        let mut ca = Layer::new("chroma");
        ca.adjust = Some(Adjust::ChromaticAberration(ChromaticAberration { strength: 89.0, edge_sharpen: 100.0, angle: -82.0, corner_boost: 77.0, dynamic_blur: 80.0 }));
        doc.layers.push(ca);
        let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
        let paper = doc.canvas_paper_fx();
        let post = doc.gpu_live_post(true);
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        let resources = atlas_resources(&stack);
        assert!(st.ensure_atlas(doc_tile_count(&doc), resources));
        st.step();
        st.set_params(bg, &stack, isolate, (512, 512), paper.as_ref(), post);
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
        let inner = tex.inner();
        let dk = (0i32, 0i32);
        let keys: Vec<Key> = (0..4).flat_map(|j| (0..4).map(move |i| (i, j))).collect();
        let targets = vec![(inner.clone(), dk, keys.clone())];
        let empty = HashSet::new();
        assert_eq!(render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, None, &empty, &empty), Some(true));
        let read_display = |st: &GpuState, inner: &GpuTileInner| -> Vec<u8> {
            let buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("chroma_fast_read"),
                size: 256 * 256 * 4,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.copy_texture_to_buffer(
                wgpu::ImageCopyTexture { texture: &inner.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(256) } },
                wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            );
            let sub = st.queue.submit([enc.finish()]);
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            st.device.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            assert!(rx.recv().ok().and_then(|r| r.ok()).is_some(), "map read");
            let out = {
                let data = slice.get_mapped_range();
                data.to_vec()
            };
            drop(slice);
            out
        };
        let check = |doc: &Document, data: &[u8], tag: &str| {
            let dr = doc.display_render();
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for y in 0..256usize {
                for x in 0..256usize {
                    let k = ((x / 64) as i32, (y / 64) as i32);
                    let full = doc.render_tile_with(k, &dr);
                    let pi = ((y % 64) * 64 + (x % 64)) * 4;
                    let w = [full[pi], full[pi + 1], full[pi + 2]];
                    let i = (y * 256 + x) * 4;
                    let g = [data[i], data[i + 1], data[i + 2]];
                    for ch in 0..3 {
                        let diff = (g[ch] as i32 - w[ch] as i32).abs();
                        if diff > worst { worst = diff; }
                        if diff > 8 {
                            bad += 1;
                            if first.is_none() { first = Some((x, y, ch, g[ch], w[ch])); }
                        }
                    }
                }
            }
            eprintln!("chroma_fast {tag}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "{tag} differs: worst={worst} first={first:?}");
        };
        let data = read_display(&st, &inner);
        check(&doc, &data, "first");
        // Второй кадр без изменений: кэш переиспользуется, результат тот же.
        assert_eq!(render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, None, &empty, &empty), Some(true));
        let data2 = read_display(&st, &inner);
        assert_eq!(data, data2, "warm cache frame differs");
        // Меняем содержимое нижнего слоя и сбрасываем кэш — кадр обязан обновиться.
        let mut px2 = vec![[0u16; 4]; 64 * 64];
        for y in 0..64 {
            for x in 0..64 {
                px2[y * 64 + x] = from_f32([0.95, 0.2, 0.15, 1.0]);
            }
        }
        let base_uid = doc.layers[0].uid;
        drop(stack);
        doc.layers[0].pixels.write_rect(70, 80, 64, 64, &px2);
        for ky in 1..=2 {
            for kx in 1..=2 {
                let k = (kx, ky);
                if let Some(t) = doc.layers[0].pixels.tiles.get(&k) {
                    st.force_tile(base_uid, k, Some(t));
                }
            }
        }
        let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
        st.set_params(bg, &stack, isolate, (512, 512), paper.as_ref(), post);
        st.chroma_cache_reset();
        assert_eq!(render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, None, &empty, &empty), Some(true));
        let data3 = read_display(&st, &inner);
        check(&doc, &data3, "refreshed");
        assert_ne!(data, data3, "cache did not refresh after base edit");
        // Слот атласа с «предпросмотром» (как после копирования из видеопамяти кисти):
        // подменяем плитку (1,0) прямо в атласе и в документе — кэш обязан её подхватить.
        {
            let mut px3 = vec![[0u16; 4]; 64 * 64];
            for y in 0..64 {
                for x in 0..64 {
                    px3[y * 64 + x] = from_f32([0.1, 0.85 - x as f32 / 128.0, 0.4 + y as f32 / 160.0, 1.0]);
                }
            }
            let slot = st.ensure_preview_tile(base_uid, (1, 0)).expect("preview slot");
            st.write_slot(slot, &px3);
            drop(stack);
            doc.layers[0].pixels.write_rect(64, 0, 64, 64, &px3);
            let (_, stack, _) = doc.gpu_stack_with(None).expect("gpu stack");
            st.chroma_cache_reset();
            assert_eq!(render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &empty, &empty), Some(true));
            let data4 = read_display(&st, &inner);
            check(&doc, &data4, "preview_slot");
            assert_ne!(data3, data4, "preview slot was not used");
        }
    }

    #[test]
    fn chroma_fast_skips_keys_outside_document_grid() {
        let Some((d, q)) = device() else { return };
        use paint_core::adjust::ChromaticAberration;
        // 300×300 → 网格 5×5. Ключ (0,5) лежит ниже холста: его добавляло кольцо reach у края
        // (len=25, index 5) и быстрый путь падал на chroma_grid[(k.1 * tw + k.0)].
        let mut doc = Document::new(300, 300);
        doc.layers.clear();
        let mut base = Layer::new("paint");
        let mut px = vec![[0u16; 4]; 300 * 300];
        for y in 0..300 {
            for x in 0..300 {
                px[y * 300 + x] = from_f32([0.2 + 0.5 * x as f32 / 299.0, 0.3, 0.8 - 0.4 * y as f32 / 299.0, 1.0]);
            }
        }
        base.pixels.write_rect(0, 0, 300, 300, &px);
        doc.layers.push(base);
        let mut ca = Layer::new("chroma");
        ca.adjust = Some(Adjust::ChromaticAberration(ChromaticAberration { strength: 80.0, edge_sharpen: 60.0, angle: 30.0, corner_boost: 50.0, dynamic_blur: 40.0 }));
        doc.layers.push(ca);
        let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
        let paper = doc.canvas_paper_fx();
        let post = doc.gpu_live_post(true);
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        let resources = atlas_resources(&stack);
        assert!(st.ensure_atlas(doc_tile_count(&doc), resources));
        st.step();
        st.set_params(bg, &stack, isolate, (300, 300), paper.as_ref(), post);
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let inner = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile").inner();
        let dk = (0i32, 1i32);
        let targets = vec![(inner, dk, vec![(0, 4), (0, 5), (1, 5), (-1, 2)])];
        let empty = HashSet::new();
        assert_eq!(render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, None, &empty, &empty), Some(true));
    }

    #[test]
    #[ignore = "замер"]
    fn chroma_fast_speed_probe() {
        let Some((d, q)) = device() else { return };
        use paint_core::adjust::ChromaticAberration;
        use paint_core::layer::Layer;
        use paint_core::pixel::from_f32;
        let make_doc = |ca: ChromaticAberration| {
            let mut doc = Document::new(1024, 1024);
            doc.layers.clear();
            let mut base = Layer::new("paint");
            let mut px = vec![[0u16; 4]; 512 * 512];
            for y in 0..512 {
                for x in 0..512 {
                    let inside = x >= 40 && x < 470 && y >= 50 && y < 450;
                    let t = x as f32 / 511.0;
                    let s = (y as f32 / 511.0 * 9.0).sin() * 0.5 + 0.5;
                    let c = if inside { [0.12 + 0.7 * t, 0.18 + 0.6 * s, 0.82 - 0.55 * t, 1.0] } else { [1.0, 1.0, 1.0, 1.0] };
                    px[y * 512 + x] = if inside { from_f32(c) } else { [0, 0, 0, 0] };
                }
            }
            base.pixels.write_rect(0, 0, 512, 512, &px);
            doc.layers.push(base);
            let mut ch = Layer::new("chroma");
            ch.adjust = Some(Adjust::ChromaticAberration(ca));
            doc.layers.push(ch);
            doc
        };
        let cases = [
            ("default", ChromaticAberration::default()),
            ("mid", ChromaticAberration { strength: 60.0, edge_sharpen: 40.0, angle: 21.0, corner_boost: 60.0, dynamic_blur: 30.0 }),
            ("high", ChromaticAberration { strength: 100.0, edge_sharpen: 100.0, angle: 27.0, corner_boost: 500.0, dynamic_blur: 100.0 }),
        ];
        let keys: Vec<Key> = vec![(0, 0), (1, 0), (0, 1), (1, 1)];
        let empty = HashSet::new();
        for (name, ca) in cases {
            let doc = make_doc(ca);
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
            let paper = doc.canvas_paper_fx();
            let post = doc.gpu_live_post(true);
            let mk = || {
                let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
                let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("state");
                let resources = atlas_resources(&stack);
                assert!(st.ensure_atlas(doc_tile_count(&doc), resources));
                st.step();
                st.set_params(bg, &stack, isolate, (1024, 1024), paper.as_ref(), post);
                let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
                let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
                let inner = tex.inner();
                (st, vec![(inner.clone(), (0i32, 0i32), keys.clone())])
            };
            // Старый общий многоходовой путь.
            let (mut old_st, targets_old) = mk();
            for _ in 0..3 {
                assert!(render_live_chain(&mut old_st, &doc, &stack, 0, &targets_old, None, &empty));
                d.poll(wgpu::Maintain::Wait);
            }
            let n = 20;
            let t0 = std::time::Instant::now();
            for _ in 0..n {
                assert!(render_live_chain(&mut old_st, &doc, &stack, 0, &targets_old, None, &empty));
                d.poll(wgpu::Maintain::Wait);
            }
            let old_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
            // Новый выделенный путь: тёплый кэш и полный сброс кэша (как после правки слоя).
            let (mut st, targets) = mk();
            for _ in 0..3 {
                assert_eq!(render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, None, &empty, &empty), Some(true));
                d.poll(wgpu::Maintain::Wait);
            }
            let t1 = std::time::Instant::now();
            for _ in 0..n {
                assert_eq!(render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, None, &empty, &empty), Some(true));
                d.poll(wgpu::Maintain::Wait);
            }
            let warm_ms = t1.elapsed().as_secs_f64() * 1000.0 / n as f64;
            let t2 = std::time::Instant::now();
            for _ in 0..10 {
                st.chroma_cache_reset();
                assert_eq!(render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, None, &empty, &empty), Some(true));
                d.poll(wgpu::Maintain::Wait);
            }
            let cold_ms = t2.elapsed().as_secs_f64() * 1000.0 / 10.0;
            eprintln!("chroma_fast_probe {name}: old={old_ms:.3} ms/frame(4 tiles) new_warm={warm_ms:.3} new_cold={cold_ms:.3}");
        }
    }

    #[test]
    #[ignore = "интеграционный (глобальный gpu_tip)"]
    fn chroma_fast_preview_stroke_no_holes() {
        let Some((d, q)) = device() else { return };
        use paint_core::adjust::ChromaticAberration;
        use paint_core::layer::Layer;
        use paint_core::{BrushParams, InputPoint, LiveStroke, Stroke};
        crate::gpu_tip::set_current(&d, &q);
        let mut doc = Document::new(1024, 1024);
        doc.layers.clear();
        doc.layers.push(Layer::new("paint"));
        let mut ch = Layer::new("chroma");
        ch.adjust = Some(Adjust::ChromaticAberration(ChromaticAberration { strength: 89.0, edge_sharpen: 100.0, angle: -82.0, corner_boost: 77.0, dynamic_blur: 80.0 }));
        doc.layers.push(ch);
        let base_uid = doc.layers[0].uid;
        let post0 = doc.gpu_live_post(true);
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        {
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
            let resources = atlas_resources(&stack);
            assert!(st.ensure_atlas(doc_tile_count(&doc), resources));
            st.step();
            let paper = doc.canvas_paper_fx();
            st.set_params(bg, &stack, isolate, (1024, 1024), paper.as_ref(), post0);
        }
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let mut displays: HashMap<(i32, i32), Arc<GpuTileInner>> = HashMap::new();
        for dy in 0..4 { for dx in 0..4 {
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            displays.insert((dx, dy), tex.inner());
        }}
        let read_tex = |inner: &GpuTileInner| -> Vec<u8> {
            let buf = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("chroma_prev_read"), size: 256 * 256 * 4,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
            });
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.copy_texture_to_buffer(
                wgpu::ImageCopyTexture { texture: &inner.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(256) } },
                wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            );
            let sub = q.submit([enc.finish()]);
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            assert!(rx.recv().ok().and_then(|r| r.ok()).is_some(), "map read");
            let out = { slice.get_mapped_range().to_vec() };
            drop(slice);
            out
        };
        let mut bp = BrushParams::default();
        bp.size = 700.0;
        bp.hardness = 0.5;
        bp.spacing = 0.1;
        bp.density = 1.0;
        bp.size_by_pressure = false;
        bp.density_by_pressure = false;
        let mut live = LiveStroke::new(vec![0], Stroke::new(bp), [30, 60, 200]);
        paint_core::tip_gpu::set_live_preview(true);
        let mut all: HashSet<Key> = HashSet::new();
        let mut holes_total = 0usize;
        let reach = 75i32;
        for i in 0..10 {
            let t = i as f32 / 9.0;
            live.stroke.add_point(InputPoint { x: 400.0 + t * 250.0, y: 500.0 + (t * 3.0).sin() * 80.0, pressure: 1.0 });
            let keys = doc.live_update(&mut live);
            eprintln!("frame {i} live_update keys={} ", keys.len());
            if keys.is_empty() { continue; }
            let cur: HashSet<Key> = keys.iter().copied().collect();
            all.extend(keys.iter().copied());
            let mut copies = Vec::new();
            for k in &cur {
                if let Some(slot) = st.ensure_preview_tile(base_uid, *k) { copies.push((*k, slot)); }
            }
            // Как в main: в грязные цели попадают только ключи с новых отпечатков и
            // плитки в пределах reach от их фактического bbox.
            let mut dirty_keys: HashSet<Key> = HashSet::new();
            for &k in &cur {
                dirty_keys.insert(k);
                if let Some(b) = live.stroke.live_tile_bbox(k) {
                    let gx0 = k.0 * 64 + b[0] - reach;
                    let gx1 = k.0 * 64 + b[1] + reach;
                    let gy0 = k.1 * 64 + b[2] - reach;
                    let gy1 = k.1 * 64 + b[3] + reach;
                    for ty in gy0.div_euclid(64).max(0)..=gy1.div_euclid(64).min(15) {
                        for tx in gx0.div_euclid(64).max(0)..=gx1.div_euclid(64).min(15) {
                            dirty_keys.insert((tx, ty));
                        }
                    }
                }
            }
            let mut targets = Vec::new();
            for dy in 0..4i32 { for dx in 0..4i32 {
                let dk = (dx, dy);
                let ks: Vec<Key> = dirty_keys.iter().copied().filter(|k| k.0 >= 0 && k.1 >= 0 && k.0 < 16 && k.1 < 16 && k.0 / 4 == dx && k.1 / 4 == dy).collect();
                if !ks.is_empty() { targets.push((displays[&dk].clone(), dk, ks)); }
            }}
            st.set_preview_copies(copies);
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
            let paper = doc.canvas_paper_fx();
            let post = doc.gpu_live_post(true);
            st.set_params(bg, &stack, isolate, (1024, 1024), paper.as_ref(), post);
            let ok = render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &all, &cur);
            eprintln!("frame {i}: all={} cur={} dirty={} ok={ok:?}", all.len(), cur.len(), dirty_keys.len());
            assert_eq!(ok, Some(true));
            d.poll(wgpu::Maintain::Wait);
            let _ = &read_tex;
            // Проверяем, что все окрашенные плитки предпросмотра имеют непрозрачные
            // пиксели (дырка = целиком прозрачная плитка).
            let mut hole_keys = Vec::new();
            for k in &all {
                if k.0 < 0 || k.1 < 0 || k.0 >= 16 || k.1 >= 16 { continue; }
                let dk = (k.0 / 4, k.1 / 4);
                let data = read_tex(&displays[&dk]);
                let ox = ((k.0 % 4) * 64) as usize;
                let oy = ((k.1 % 4) * 64) as usize;
                let mut nonz = 0usize;
                for y in 0..64 { for x in 0..64 {
                    let a = data[((oy + y) * 256 + ox + x) * 4 + 3];
                    if a > 0 { nonz += 1; }
                }}
                if nonz == 0 { hole_keys.push(*k); }
            }
            if !hole_keys.is_empty() {
                holes_total += hole_keys.len();
                eprintln!("HOLE frame {i}: n={} keys={:?}", hole_keys.len(), &hole_keys[..hole_keys.len().min(12)]);
            }
        }
        paint_core::tip_gpu::set_live_preview(false);
        let _ = doc.live_finish(live);
        assert_eq!(holes_total, 0, "transparent preview tiles (white holes)");
    }

    #[test]
    fn unified_params_gradient_and_big_margin_match_cpu() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        use paint_core::adjust::{ChromaticAberration, Stop};
        use paint_core::blend::BlendMode;
        use paint_core::filters::Levels;
        let run = |doc: &Document, base_only: bool, keys: &[Key], name: &str| {
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
            let got = render_tile_batch_state(&mut st, doc, keys, None, base_only).expect("gpu render");
            let dr = doc.display_render();
            let mut dr = dr;
            dr.skip_canvas_paper = base_only;
            let mut worst = 0i32;
            let mut bad = 0usize;
            let mut first = None;
            for (i, k) in keys.iter().enumerate() {
                let want = doc.render_tile_with(*k, &dr);
                for (p, (&g, &w)) in got[i].iter().zip(want.iter()).enumerate() {
                    let diff = (g as i32 - w as i32).abs();
                    if diff > worst { worst = diff; }
                    if diff > 8 {
                        bad += 1;
                        if first.is_none() { first = Some((*k, p / 4, (p / 4) % 64, p % 4, g, w)); }
                    }
                }
            }
            eprintln!("unified {name}: worst={worst} bad(>8)={bad} first={first:?}");
            assert_eq!(bad, 0, "{name} differs from CPU: worst={worst} first={first:?}");
        };
        let curve1 = || {
            let mut c = paint_core::paper::default_curve();
            c.master[1].output = 0.22;
            c.master[2].output = 0.68;
            c
        };
        let curve2 = || {
            let mut c = paint_core::paper::default_curve();
            c.master[1].output = 0.78;
            c.master[2].output = 0.35;
            c.per_channel[0][1].output = 0.15;
            c.per_channel[2][2].output = 0.92;
            c
        };
        let keys = [(0, 0), (1, 0), (0, 1), (1, 1)];
        let make_curve_layer = |name: &str, c: paint_core::curves::Curves, mode: BlendMode, op: f32| {
            let mut l = Layer::new(name);
            l.adjust = Some(Adjust::Curves(c));
            l.mode = mode;
            l.opacity = op;
            l
        };
        let make_bc_layer = |name: &str, brightness: i32, contrast: i32| {
            let mut l = Layer::new(name);
            l.adjust = Some(Adjust::from_text(&format!("bright {brightness} {contrast} 0")).unwrap());
            l
        };

        // 1) Одиночный проход: две разные Curves + два разных plain BC; полупрозрачная база.
        let mut doc = build_doc(None, None, None);
        doc.layers[0].opacity = 0.65;
        doc.layers.push(make_curve_layer("c1", curve1(), BlendMode::Normal, 1.0));
        doc.layers.push(make_curve_layer("c2", curve2(), BlendMode::Normal, 1.0));
        doc.layers.push(make_bc_layer("bc1", 35, 40));
        doc.layers.push(make_bc_layer("bc2", -25, -60));
        run(&doc, false, &keys, "two_curves_two_bc_single");

        // 2) Одиночный проход Details: под ним две Curves, два BC и 100-стоповый GradientMap.
        let det = Details { sharpness: 25.0, clarity: 20.0, dehaze: 8.0, structure: 18.0, center: 12.0, emboss: 0.0 };
        let mut doc = build_doc_details(det);
        doc.layers[0].opacity = 0.7;
        doc.layers.insert(1, make_curve_layer("c1", curve1(), BlendMode::Normal, 1.0));
        doc.layers.insert(2, make_curve_layer("c2", curve2(), BlendMode::Normal, 1.0));
        doc.layers.insert(3, make_bc_layer("bc1", 40, 25));
        doc.layers.insert(4, make_bc_layer("bc2", -30, 55));
        let mut gm = Vec::new();
        for i in 0..100 {
            let t = i as f32 / 99.0;
            gm.push(Stop { at: t, color: [(t * 255.0) as u8, ((1.0 - t) * 200.0) as u8, ((0.5 + 0.5 * (i as f32 * 0.37).sin()) * 255.0) as u8] });
        }
        let mut gl = Layer::new("grad100");
        gl.adjust = Some(Adjust::GradientMap(gm));
        // вставить над базой, но под Details
        let di = doc.layers.iter().position(|l| matches!(l.adjust, Some(Adjust::Details(_)))).unwrap();
        doc.layers.insert(di, gl);
        run(&doc, false, &keys, "details_below_two_curves_two_bc_grad100");

        // 3) Цепочка: две Curves + два BC + Halftone + Details + LineArt (все стадии используют свои слоты/коэффициенты).
        let mut doc = build_doc(Some(CmykScreen::default()), Some(Halftone::default()), None);
        doc.layers[0].opacity = 0.75;
        doc.layers.push(make_curve_layer("c1", curve1(), BlendMode::Normal, 1.0));
        doc.layers.push(make_curve_layer("c2", curve2(), BlendMode::Multiply, 0.8));
        doc.layers.push(make_bc_layer("bc1", 30, 45));
        doc.layers.push(make_bc_layer("bc2", -20, -35));
        let mut dl = Layer::new("details");
        dl.adjust = Some(Adjust::Details(det));
        doc.layers.push(dl);
        let mut ll = Layer::new("lineart");
        ll.adjust = Some(Adjust::LineArt(la(9.0, LineArtBlend::Multiply, [0, 0, 0])));
        doc.layers.push(ll);
        run(&doc, false, &keys, "chain_two_curves_two_bc_cmyk_half_details_lineart");

        // 4) Запас >320 px (бывший предел): три хроматические аберрации + Details + LineArt.
        let mut doc = build_doc_details(det);
        for i in 0..3 {
            let mut ch = Layer::new(&format!("chroma{i}"));
            ch.adjust = Some(Adjust::ChromaticAberration(ChromaticAberration {
                strength: 100.0,
                edge_sharpen: 100.0,
                angle: 20.0 + i as f32 * 15.0,
                corner_boost: 200.0,
                dynamic_blur: 100.0,
            }));
            doc.layers.push(ch);
        }
        let mut ll = Layer::new("lineart");
        ll.adjust = Some(Adjust::LineArt(la(8.0, LineArtBlend::Normal, [0, 0, 0])));
        doc.layers.push(ll);
        run(&doc, false, &keys, "chain_margin_over_320_dynamic_chunk");

        // 5) Цепочка + «小p» канвасная текстура (paper применимо в chain_out, а не только в одиночном проходе).
        let make_paper = |doc: &mut Document| {
            let gray: Vec<u8> = (0..32 * 32).map(|i| ((i * 37 + i / 32 * 11) % 256) as u8).collect();
            let tex = Arc::new(paint_core::paper::PaperTexture { width: 32, height: 32, gray, rgb: None });
            let mut c = paint_core::paper::default_curve();
            c.master[1].output = 0.22;
            c.master[2].output = 0.72;
            doc.canvas_paper = Some(paint_core::paper::Paper {
                name: "test".into(),
                enabled: true,
                strength: 100,
                scale: 85,
                flag: 0,
                texture: Some(tex),
                rotation: 13.0,
                tex_color: paint_core::paper::TexColorMode::Mono,
                color_mode: paint_core::paper::PaperColorMode::XiaoP,
                curve: c,
            });
        };
        let mut doc = build_doc_details(det);
        make_paper(&mut doc);
        let mut ll = Layer::new("lineart");
        ll.adjust = Some(Adjust::LineArt(la(9.0, LineArtBlend::Normal, [0, 0, 0])));
        doc.layers.push(ll);
        run(&doc, false, &keys, "chain_details_lineart_paper");
        run(&doc, true, &keys, "chain_details_lineart_paper_base_only");
    }

    #[test]
    #[ignore = "замер"]
    fn chain_chroma_speed_probe() {
        let Some((d, q)) = device() else { return };
        use paint_core::adjust::{ChromaticAberration, Details, LineArt, LineArtBlend};
        use paint_core::blend::BlendMode;
        use paint_core::layer::Layer;
        use paint_core::pixel::{from_f32, ONE};
        let det = Details { sharpness: 25.0, clarity: 20.0, dehaze: 8.0, structure: 18.0, center: 12.0, emboss: 0.0 };
        let keys: Vec<Key> = vec![(0, 0), (1, 0), (0, 1), (1, 1)];
        let make_base = |layers: usize| {
            let mut doc = Document::new(2048, 2048);
            doc.layers.clear();
            for i in 0..layers {
                let mut l = Layer::new(["paint0", "paint1", "paint2", "paint3", "paint4", "paint5"][i.min(5)]);
                let mut px = vec![[0u16; 4]; 128 * 128];
                for y in 0..128usize {
                    for x in 0..128usize {
                        let inside = x >= 18 && x < 112 && y >= 22 && y < 106;
                        let t = x as f32 / 127.0;
                        let s = (y as f32 / 127.0 * 12.0).sin() * 0.5 + 0.5;
                        let k = i as f32 * 0.11;
                        let c = if inside {
                            [0.15 + 0.7 * t * (1.0 - k), 0.2 + 0.6 * s * (1.0 - 0.5 * k), 0.8 - 0.55 * t + k * 0.2, 1.0]
                        } else {
                            [1.0, 1.0, 1.0, 1.0]
                        };
                        px[y * 128 + x] = if inside { from_f32(c) } else { [0, 0, 0, 0] };
                    }
                }
                l.pixels.write_rect(0, 0, 128, 128, &px);
                if i > 0 {
                    l.opacity = 0.65;
                    l.mode = BlendMode::Screen;
                }
                doc.layers.push(l);
            }
            doc
        };
        let mk_chroma = |doc: &mut Document, ca: ChromaticAberration| {
            let mut ch = Layer::new("chroma");
            ch.adjust = Some(Adjust::ChromaticAberration(ca));
            doc.layers.push(ch);
        };
        let mk_details = |doc: &mut Document| {
            let mut dl = Layer::new("details");
            dl.adjust = Some(Adjust::Details(det));
            doc.layers.push(dl);
        };
        let mk_line = |doc: &mut Document| {
            let mut ll = Layer::new("lineart");
            ll.adjust = Some(Adjust::LineArt(LineArt {
                intensity: 100.0,
                thickness: 9.0,
                sharpness: 50.0,
                shadows: 50.0,
                midtones: 50.0,
                highlights: 50.0,
                color: [0, 0, 0],
                blend: LineArtBlend::Multiply,
                ..Default::default()
            }));
            doc.layers.push(ll);
        };
        let def = ChromaticAberration::default();
        let mid = ChromaticAberration { strength: 60.0, edge_sharpen: 40.0, angle: 21.0, corner_boost: 60.0, dynamic_blur: 30.0 };
        let high = ChromaticAberration { strength: 100.0, edge_sharpen: 100.0, angle: 27.0, corner_boost: 500.0, dynamic_blur: 100.0 };
        let scenarios: Vec<(&str, Document)> = vec![
            ("4layers", make_base(4)),
            ("1layer+chroma_default", { let mut x = make_base(1); mk_chroma(&mut x, def); x }),
            ("4layers+chroma_default", { let mut x = make_base(4); mk_chroma(&mut x, def); x }),
            ("4layers+chroma_mid", { let mut x = make_base(4); mk_chroma(&mut x, mid); x }),
            ("4layers+chroma_high", { let mut x = make_base(4); mk_chroma(&mut x, high); x }),
            ("4layers+details+chroma_high", { let mut x = make_base(4); mk_details(&mut x); mk_chroma(&mut x, high); x }),
            ("4layers+details+lineart+chroma_high", { let mut x = make_base(4); mk_details(&mut x); mk_chroma(&mut x, high); mk_line(&mut x); x }),
        ];
        for (name, doc) in scenarios {
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
            let margin = spatial_margin(&stack, (doc.width as i32, doc.height as i32));
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("state");
            let resources = atlas_resources(&stack);
            assert!(st.ensure_atlas(doc_tile_count(&doc), resources));
            st.step();
            let paper = doc.canvas_paper_fx();
            let post = doc.gpu_live_post(doc.has_adjust_layer());
            st.set_params(bg, &stack, isolate, (doc.width as i32, doc.height as i32), paper.as_ref(), post);
            let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            let inner = tex.inner();
            let targets = vec![(inner.clone(), (0i32, 0i32), keys.clone())];
            for _ in 0..3 {
                assert!(render_live_chain(&mut st, &doc, &stack, 0, &targets, None, &HashSet::new()));
                d.poll(wgpu::Maintain::Wait);
            }
            let n = 20;
            let t0 = std::time::Instant::now();
            for _ in 0..n {
                assert!(render_live_chain(&mut st, &doc, &stack, 0, &targets, None, &HashSet::new()));
                d.poll(wgpu::Maintain::Wait);
            }
            let per_tile = t0.elapsed().as_secs_f64() * 1000.0 / (n as f64 * keys.len() as f64);
            eprintln!("chroma_probe {name}: margin={margin} w={} gpu={per_tile:.3} ms/tile", 64 + 2 * margin);
        }
        let _ = ONE;
    }

    #[test]
    #[ignore = "замер"]
    fn point_adjustments_speed_probe() {
        let Some((d, q)) = device() else { return };
        use paint_core::adjust::{ColorBalance, ColorBalanceZone};
        use paint_core::blend::BlendMode;
        use paint_core::filters::{HueSaturation, Levels};
        let mut doc = Document::new(512, 512);
        doc.layers.clear();
        doc.background = None;
        doc.bg_code = 0;
        let mut big = Layer::new("paint");
        let mut px = vec![[0u16; 4]; 512 * 512];
        for y in 0..512usize {
            for x in 0..512usize {
                let t = x as f32 / 511.0;
                let s = (y as f32 / 511.0 * 12.0).sin() * 0.5 + 0.5;
                px[y * 512 + x] = from_f32([0.15 + 0.7 * t, 0.2 + 0.6 * s, 0.8 - 0.55 * t, 1.0]);
            }
        }
        big.pixels.write_rect(0, 0, 512, 512, &px);
        doc.layers.push(big);
        let mut l1 = Layer::new("levels");
        l1.adjust = Some(Adjust::Levels(Levels { in_black: 18, in_white: 232, gamma: 1.35, out_black: 10, out_white: 245 }));
        doc.layers.push(l1);
        let mut l2 = Layer::new("huesat");
        l2.adjust = Some(Adjust::HueSaturation(HueSaturation { hue: 35, saturation: 25, luminance: 10, colorize: false }));
        l2.opacity = 0.8;
        l2.mode = BlendMode::Screen;
        doc.layers.push(l2);
        let mut l3 = Layer::new("balance");
        l3.adjust = Some(Adjust::ColorBalance(ColorBalance {
            shadows: ColorBalanceZone { cyan_red: 25, magenta_green: -15, yellow_blue: 10 },
            midtones: ColorBalanceZone { cyan_red: -10, magenta_green: 20, yellow_blue: -15 },
            highlights: ColorBalanceZone { cyan_red: 12, magenta_green: -8, yellow_blue: 18 },
            preserve_luminosity: true,
            tolerance: 0,
        }));
        doc.layers.push(l3);
        let keys: Vec<Key> = (0..8).flat_map(|y| (0..8).map(move |x| (x, y))).collect();
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        let _ = render_tile_batch_state(&mut st, &doc, &keys, None, false).expect("warmup gpu");
        let n = 5;
        let t = std::time::Instant::now();
        for _ in 0..n {
            let _ = render_tile_batch_state(&mut st, &doc, &keys, None, false).expect("gpu batch");
        }
        let gpu_ms = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
        let dr = doc.display_render();
        let t = std::time::Instant::now();
        let tiles = doc.render_tiles_with(&keys, &dr);
        let cpu_ms = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "point_probe: {} плиток (Levels+HueSat+ColorBalance) GPU {:.2} ms, CPU {:.2} ms, ускорение {:.1}x (tiles={})",
            keys.len(), gpu_ms, cpu_ms, cpu_ms / gpu_ms.max(1e-9), tiles.len()
        );
    }

    #[test]
    #[ignore = "замер"]
    fn batch_render_speed_probe() {
        let Some((d, q)) = device() else { return };
        let mut doc = Document::new(512, 512);
        doc.layers.clear();
        doc.background = None;
        doc.bg_code = 0;
        let mut base = Layer::new("paint");
        let mut px = vec![[0u16; 4]; 512 * 512];
        for y in 0..512usize {
            for x in 0..512usize {
                let inside = (x / 64 + y / 64) % 2 == 0;
                let t = x as f32 / 511.0;
                let s = (y as f32 / 511.0 * 12.0).sin() * 0.5 + 0.5;
                px[y * 512 + x] = if inside {
                    from_f32([0.15 + 0.7 * t, 0.2 + 0.6 * s, 0.8 - 0.55 * t, 1.0])
                } else {
                    [0, 0, 0, 0]
                };
            }
        }
        base.pixels.write_rect(0, 0, 512, 512, &px);
        doc.layers.push(base);
        let mut l = Layer::new("details");
        l.adjust = Some(Adjust::Details(Details { sharpness: 30.0, clarity: 25.0, dehaze: 10.0, structure: 20.0, center: 15.0, emboss: 0.0 }));
        doc.layers.push(l);
        let gray: Vec<u8> = (0..32 * 32).map(|i| ((i * 37 + i / 32 * 11) % 256) as u8).collect();
        let tex = Arc::new(paint_core::paper::PaperTexture { width: 32, height: 32, gray, rgb: None });
        doc.canvas_paper = Some(paint_core::paper::Paper {
            name: "test".into(),
            enabled: true,
            strength: 100,
            scale: 85,
            flag: 0,
            texture: Some(tex),
            rotation: 13.0,
            tex_color: paint_core::paper::TexColorMode::Mono,
            color_mode: paint_core::paper::PaperColorMode::XiaoP,
            curve: paint_core::paper::default_curve(),
        });
        let keys: Vec<Key> = (0..8).flat_map(|y| (0..8).map(move |x| (x, y))).collect();
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        let _ = render_tile_batch_state(&mut st, &doc, &keys, None, true).expect("warmup gpu");
        let n = 5;
        let t = std::time::Instant::now();
        for _ in 0..n {
            let _ = render_tile_batch_state(&mut st, &doc, &keys, None, true).expect("gpu batch");
        }
        let gpu_ms = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
        let mut dr = doc.display_render();
        dr.skip_canvas_paper = true;
        let t = std::time::Instant::now();
        let tiles = doc.render_tiles_with(&keys, &dr);
        let cpu_ms = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "batch_probe: {} плиток (Details+XiaoP, прозрачный SSSP) GPU {:.2} ms/пачка, CPU {:.2} ms/пачка, ускорение {:.1}x (rgba tiles={})",
            keys.len(),
            gpu_ms,
            cpu_ms,
            cpu_ms / gpu_ms.max(1e-9),
            tiles.len()
        );
    }

    #[test]
    fn liquify_display_matches_cpu_after_steps() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        let mut doc = build_doc_layers(4, Some(CmykScreen::default()), Some(Halftone::default()), Some(la(9.0, LineArtBlend::Multiply, [0, 0, 0])));
        let mut session = crate::gpu_liquify::Session::new(d.clone(), q.clone(), &doc, vec![vec![0]], vec![0], 0, 0).expect("liquify session");
        let pts = [([64.0, 64.0], [6.0, 2.0]), ([72.0, 66.0], [6.0, 2.0])];
        let changed = session.steps(&mut doc, &pts, 40.0, 0.5, 0.8, 0).expect("liquify steps");
        assert!(!changed.is_empty());
        check_display(&d, &q, &doc, "after_liquify_4layers_3adj");
    }

    /// Полный путь «пластика пишет прямо в атлас GPU-показа»: после шагов показанные
    /// видеокартой плитки должны совпасть с CPU-эталоном (4 слоя + CMYK + сетка + линии),
    /// а `finish_live` — перенести в документ ровно те же пиксели.
    #[test]
    fn liquify_live_gpu_display_and_finish_match_cpu() {
        let Some((d, q)) = device() else { return };
        paint_core::document::set_line_art_field_gpu(None);
        let mk = || build_doc_layers(4, Some(CmykScreen::default()), Some(Halftone::default()), Some(la(9.0, LineArtBlend::Multiply, [0, 0, 0])));
        let mut doc_cpu = mk();
        let mut doc_live = mk();
        let pts = [([64.0, 64.0], [6.0, 2.0]), ([72.0, 66.0], [6.0, 2.0])];
        let mut session_cpu = crate::gpu_liquify::Session::new(d.clone(), q.clone(), &doc_cpu, vec![vec![0]], vec![0], 0, 0).expect("liquify cpu session");
        let ch_cpu = session_cpu.steps(&mut doc_cpu, &pts, 40.0, 0.5, 0.8, 0).expect("steps cpu");
        assert!(!ch_cpu.is_empty());

        // Глобальное состояние gpu_live — как в приложении.
        let (bg, stack, isolate) = doc_live.gpu_stack_with(None).expect("gpu stack");
        let keys = [(0, 0), (1, 0), (0, 1), (1, 1)];
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        assert!(st.ensure_atlas(doc_tile_count(&doc_live), atlas_resources(&stack)));
        st.step();
        let post = doc_live.gpu_live_post(stack.iter().any(|o| !matches!(o, GpuOp::Layer(..))));
        st.set_params(bg, &stack, isolate, (doc_live.width as i32, doc_live.height as i32), None, post);
        for op in &stack {
            if let GpuOp::Layer(l, _, _) = op {
                for k in keys {
                    st.ensure_tile(l.uid, k, tile_of(&doc_live, l.uid, k));
                }
            }
        }
        *state_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some(st);

        let mut session_live = crate::gpu_liquify::Session::new(d.clone(), q.clone(), &doc_live, vec![vec![0]], vec![0], 0, 0).expect("liquify live session");
        session_live.warmup();
        let ch_live = session_live.steps_live(&pts, 40.0, 0.5, 0.8, 0).expect("steps live");
        assert!(!ch_live.is_empty(), "steps_live must touch tiles");
        assert!(session_live.live_pending());

        // Собрать показ из того же атласа, куда писала пластика, и сравнить с CPU-эталоном.
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let mut st_guard = state_cell().lock().unwrap_or_else(|e| e.into_inner());
        let mut st = st_guard.as_mut().unwrap();
        let mut entries: Vec<[u32; 8]> = Vec::new();
        let mut instances: Vec<[u32; 8]> = Vec::new();
        let mut passes = Vec::new();
        let mut targets = Vec::new();
        let mut la_keys = Vec::new();
        let mut la_slots: Vec<Vec<u32>> = Vec::new();
        let mut det_keys = Vec::new();
        let mut det_slots: Vec<Vec<u32>> = Vec::new();
        for k in keys {
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            let inner = tex.inner();
            let start = entries.len();
            for (si, op) in stack.iter().enumerate() {
                match op {
                    GpuOp::Layer(l, m, o) => {
                        // Важно: у пустой плитки документа слот может уже содержать живые
                        // пиксели пластики — ensure_tile обязан вернуть его, а не None.
                        if let Some(slot) = st.ensure_tile(l.uid, k, tile_of(&doc_live, l.uid, k)) {
                            entries.push([slot, *m, o.to_bits(), 0, k.0 as u32, k.1 as u32, u32::MAX, 0]);
                        }
                    }
                    GpuOp::LineArt(..) => {
                        let below_uids: Vec<u64> = stack[..si].iter().filter_map(|o| match o {
                            GpuOp::Layer(l, _, _) => Some(l.uid),
                            _ => None,
                        }).collect();
                        let mut slots: Vec<u32> = Vec::with_capacity(9 * below_uids.len());
                        for l_uid in below_uids {
                            for dy in -1..=1i32 {
                                for dx in -1..=1i32 {
                                    let nk = (k.0 + dx, k.1 + dy);
                                    slots.push(st.slots.get(&(l_uid, nk)).map(|s| s.slot).unwrap_or(u32::MAX));
                                }
                            }
                        }
                        let idx = la_keys.len() as u32;
                        la_keys.push(k);
                        la_slots.push(slots);
                        entries.push([TAG_LINEART, 0, 1.0f32.to_bits(), idx, k.0 as u32, k.1 as u32, u32::MAX, 0]);
                    }
                    GpuOp::Details(..) => {
                        let below_uids: Vec<u64> = stack[..si].iter().filter_map(|o| match o {
                            GpuOp::Layer(l, _, _) => Some(l.uid),
                            _ => None,
                        }).collect();
                        let mut slots: Vec<u32> = Vec::with_capacity(9 * below_uids.len());
                        for l_uid in below_uids {
                            for dy in -1..=1i32 {
                                for dx in -1..=1i32 {
                                    let nk = (k.0 + dx, k.1 + dy);
                                    slots.push(st.slots.get(&(l_uid, nk)).map(|s| s.slot).unwrap_or(u32::MAX));
                                }
                            }
                        }
                        let idx = det_keys.len() as u32;
                        det_keys.push(k);
                        det_slots.push(slots);
                        entries.push([TAG_DETAILS, 0, 1.0f32.to_bits(), idx, k.0 as u32, k.1 as u32, u32::MAX, param_base_of(&stack, si)]);
                    }
                    _ => {
                        if let Some(e) = op_entry(&mut st, &stack, si, op, None, k) {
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
        st.set_details_keys(det_keys, det_slots);
        st.set_preview_copies(Vec::new());
        assert!(st.submit(entries, instances, passes));
        let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_live_test") });
        st.prepare(&mut enc);
        let cmd = enc.finish();
        drop(st_guard);
        let sub = q.submit([cmd]);
        d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
        let dr = doc_cpu.display_render();
        let (mut worst, mut bad, mut n) = (0i32, 0usize, 0usize);
        for (i, k) in keys.iter().enumerate() {
            let want = doc_cpu.render_tile_with(*k, &dr);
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
                        n += 1;
                    }
                }
            }
            drop(data);
            buf.unmap();
        }
        eprintln!("liquify live display: worst={worst} bad(>8)={bad} of {n}");
        assert!(worst <= 16 && (bad as f64) < (n as f64) * 0.002, "live GPU display differs from CPU: worst={worst} bad={bad}/{n}");

        // Конец мазка: один разбор — документ должен стать точно как после CPU-шагов.
        let fin = session_live.finish_live(&mut doc_live).expect("finish_live");
        assert!(!fin.is_empty());
        assert!(!session_live.live_pending());
        let mut diff_tiles = 0usize;
        let mut diff_px = 0usize;
        for (a, b) in doc_live.layers.iter().zip(doc_cpu.layers.iter()) {
            if a.adjust.is_some() || b.adjust.is_some() { continue; }
            let mut all: Vec<Key> = a.pixels.tiles.keys().chain(b.pixels.tiles.keys()).copied().collect();
            all.sort_unstable();
            all.dedup();
            for k in all {
                match (a.pixels.tiles.get(&k), b.pixels.tiles.get(&k)) {
                    (Some(ta), Some(tb)) => {
                        if ta.0 != tb.0 {
                            diff_tiles += 1;
                            diff_px += ta.0.iter().zip(tb.0.iter()).filter(|(p, q)| p != q).count();
                        }
                    }
                    (None, None) => {}
                    _ => diff_tiles += 1,
                }
            }
        }
        assert_eq!(diff_tiles, 0, "finish_live doc differs from CPU steps: tiles={diff_tiles} px={diff_px}");
        *state_cell().lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn fill_layer_tiles(layer: &mut Layer, w: u32, h: u32, seed: usize) {
        let tw = (w + 63) / 64;
        let th = (h + 63) / 64;
        for ty in 0..th {
            for tx in 0..tw {
                let mut px = vec![[0u16; 4]; 4096];
                for ly in 0..64 {
                    for lx in 0..64 {
                        let gx = tx * 64 + lx;
                        let gy = ty * 64 + ly;
                        let c = if gx < w && gy < h {
                            let t = gx as f32 / w as f32;
                            let s = (gy as f32 / h as f32 * 9.0).sin() * 0.5 + 0.5;
                            let k = seed as f32 * 0.08;
                            [0.14 + 0.7 * t * (1.0 - k), 0.18 + 0.6 * s * (1.0 - 0.5 * k), 0.8 - 0.5 * t + 0.1 * k, 1.0]
                        } else {
                            [0.0, 0.0, 0.0, 0.0]
                        };
                        px[(ly * 64 + lx) as usize] = paint_core::pixel::from_f32(c);
                    }
                }
                layer.pixels.tiles.insert((tx as i32, ty as i32), paint_core::tile::Tile(px.into_boxed_slice()));
            }
        }
    }

    /// Замер: пластика с диаметром кисти 1000 px и тремя коррекциями (4 слоя + CMYK +
    /// «сетка» + «линии») — GPU-показ против прежнего CPU-пересчёта.
    /// `cargo test --release -p paint-app --bin GrazySAI liquify_1000px_adjust_gpu_live_probe -- --ignored --nocapture`
    #[test]
    #[ignore = "замер"]
    fn liquify_1000px_adjust_gpu_live_probe() {
        use crate::gpu_liquify;
        let Some((d, q)) = device() else { eprintln!("skip: no gpu"); return };
        // Сначала — как в прежнем CPU-пути: глобальное GPU-поле «линий» установлено.
        paint_core::document::set_line_art_field_gpu(None);
        let (w, h) = (3000u32, 2000u32);
        let mut doc = Document::new(w, h);
        doc.layers.clear();
        for i in 0..4 {
            let mut l = Layer::new("paint");
            l.opacity = match i { 1 => 0.78, 2 => 0.55, 3 => 0.9, _ => 1.0 };
            fill_layer_tiles(&mut l, w, h, i);
            doc.layers.push(l);
        }
        let mut c = Layer::new("cmyk");
        c.adjust = Some(Adjust::CmykScreenPrint(CmykScreen::default()));
        doc.layers.push(c);
        let mut hf = Layer::new("halftone");
        hf.adjust = Some(Adjust::Halftone(Halftone::default()));
        doc.layers.push(hf);
        let mut ln = Layer::new("line");
        let mut la_cfg = LineArt::default();
        if let Ok(v) = std::env::var("LIQ_PROBE_LINEART") {
            if let Ok(t) = v.parse::<f32>() {
                la_cfg.thickness = t;
            }
        }
        ln.adjust = Some(Adjust::LineArt(la_cfg));
        doc.layers.push(ln);

        let med = |v: &mut Vec<f64>| {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            v[v.len() / 2]
        };
        let radius = 500.0f32;
        // Кадр = одно движение указателя на 128 px → два шага пластики (как в liquify_move).
        let frame_pts = |fx: f32| ([([fx + 64.0, 1000.0], [64.0, 0.0]), ([fx + 128.0, 1000.0], [64.0, 0.0])], fx + 128.0);

        // ---- GPU-путь (gpu_live) ----
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu live state");
        let tw = (w as i32 + 63) / 64;
        let th = (h as i32 + 63) / 64;
        {
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
            let layers_n = stack.iter().filter(|op| matches!(op, GpuOp::Layer(..))).count();
            assert!(st.ensure_atlas(doc_tile_count(&doc), layers_n));
            st.step();
            let post = doc.gpu_live_post(stack.iter().any(|o| !matches!(o, GpuOp::Layer(..))));
            st.set_params(bg, &stack, isolate, (doc.width as i32, doc.height as i32), None, post);
            for op in &stack {
                if let GpuOp::Layer(l, _, _) = op {
                    for ky in 0..th {
                        for kx in 0..tw {
                            st.ensure_tile(l.uid, (kx, ky), tile_of(&doc, l.uid, (kx, ky)));
                        }
                    }
                }
            }
        }
        // Как в приложении: состояние одно на процесс; steps_live пишет в этот же атлас.
        *state_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some(st);
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let mut tex_map: std::collections::HashMap<Key, usize> = std::collections::HashMap::new();
        let mut textures: Vec<GpuTileTex> = Vec::new();
        for dky in 1..7 {
            for dkx in 3..13 {
                let tex = {
                    let mut g = state_cell().lock().unwrap_or_else(|e| e.into_inner());
                    g.as_mut().unwrap().new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile")
                };
                tex_map.insert((dkx, dky), textures.len());
                textures.push(tex);
            }
        }
        let mut session = gpu_liquify::Session::new(d.clone(), q.clone(), &doc, vec![vec![0]], vec![0], 0, 0).expect("liquify session");
        session.warmup();
        {
            let mut g = state_cell().lock().unwrap_or_else(|e| e.into_inner());
            g.as_mut().unwrap().warmup();
        }
        d.poll(wgpu::Maintain::Wait);
        let (mut gpu_frame, mut gpu_step_t, mut gpu_build, mut gpu_exec) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut force_t, mut rest_t, mut prep_t, mut wait_t) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut fx = 1400.0f32;
        let (mut first_keys, mut first_dirty, mut first_inst, mut first_ent) = (0usize, 0usize, 0usize, 0usize);
        for fi in 0..10 {
            let (pts, next_x) = frame_pts(fx);
            fx = next_x;
            let t0 = std::time::Instant::now();
            let changed = session.steps_live(&pts, radius, 0.5, 0.8, 0).expect("steps live");
            let t_step = t0.elapsed();
            let t1 = std::time::Instant::now();
            let _ = &changed;
            let mut guard = state_cell().lock().unwrap_or_else(|e| e.into_inner());
            let mut st = guard.as_mut().unwrap();
            st.step();
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("gpu stack");
            let below_uids: Vec<u64> = stack.iter().filter_map(|o| match o {
                GpuOp::Layer(l, _, _) => Some(l.uid),
                _ => None,
            }).collect();
            let mut keys: Vec<Key> = Vec::new();
            for (_, ks) in &changed {
                keys.extend(ks.iter().copied());
            }
            let t_force_end = std::time::Instant::now();
            // Соседи 3×3: поле «линий» у края плитки зависит от соседей.
            let mut dirty: Vec<Key> = keys.clone();
            for &(x, y) in &keys {
                for dy in -1..=1i32 {
                    for dx in -1..=1i32 {
                        if (dx != 0 || dy != 0) && x + dx >= 0 && y + dy >= 0 && x + dx < tw && y + dy < th {
                            dirty.push((x + dx, y + dy));
                        }
                    }
                }
            }
            dirty.sort_unstable();
            dirty.dedup();
            let post = doc.gpu_live_post(stack.iter().any(|o| !matches!(o, GpuOp::Layer(..))));
            st.set_params(bg, &stack, isolate, (doc.width as i32, doc.height as i32), None, post);
            let mut by_dk: std::collections::BTreeMap<Key, Vec<Key>> = std::collections::BTreeMap::new();
            for &k in &dirty {
                by_dk.entry((k.0.div_euclid(4), k.1.div_euclid(4))).or_default().push(k);
            }
            let mut entries: Vec<[u32; 8]> = Vec::new();
            let mut instances: Vec<[u32; 8]> = Vec::new();
            let mut passes: Vec<(Arc<GpuTileInner>, usize, usize)> = Vec::new();
            let mut la_keys: Vec<Key> = Vec::new();
            let mut la_slots: Vec<Vec<u32>> = Vec::new();
            let mut la_map: std::collections::HashMap<Key, u32> = std::collections::HashMap::new();
            for (dk, dkeys) in by_dk {
                let Some(&ti) = tex_map.get(&dk) else { continue };
                let inner = textures[ti].inner();
                let inst_start = instances.len();
                for k in dkeys {
                    let start = entries.len();
                    for (si, op) in stack.iter().enumerate() {
                        match op {
                            GpuOp::Layer(l, m, o) => {
                                if let Some(slot) = st.ensure_tile(l.uid, k, tile_of(&doc, l.uid, k)) {
                                    entries.push([slot, *m, o.to_bits(), 0, k.0 as u32, k.1 as u32, u32::MAX, 0]);
                                }
                            }
                            GpuOp::LineArt(..) => {
                                let idx = if let Some(&i) = la_map.get(&k) {
                                    i
                                } else {
                                    let mut slots: Vec<u32> = Vec::with_capacity(9 * below_uids.len());
                                    for &lu in &below_uids {
                                        for dy in -1..=1i32 {
                                            for dx in -1..=1i32 {
                                                let nk = (k.0 + dx, k.1 + dy);
                                                slots.push(st.slots.get(&(lu, nk)).map(|s| s.slot).unwrap_or(u32::MAX));
                                            }
                                        }
                                    }
                                    let i = la_keys.len() as u32;
                                    la_keys.push(k);
                                    la_slots.push(slots);
                                    la_map.insert(k, i);
                                    i
                                };
                                entries.push([TAG_LINEART, 0, 1.0f32.to_bits(), idx, k.0 as u32, k.1 as u32, u32::MAX, 0]);
                            }
                            _ => {
                                if let Some(e) = op_entry(&mut st, &stack, si, op, None, k) {
                                    entries.push(e);
                                }
                            }
                        }
                    }
                    let count = entries.len() - start;
                    let (ox, oy) = key_origin(k, dk, 0);
                    if ox >= 0 && oy >= 0 && ox + 64 <= 256 && oy + 64 <= 256 {
                        instances.push(instance(start, count, ox, oy, 0));
                    }
                }
                let count = instances.len() - inst_start;
                if count > 0 {
                    passes.push((inner, inst_start, count));
                }
            }
            st.set_lineart_keys(la_keys, la_slots);
            st.set_preview_copies(Vec::new());
            if fi == 0 {
                first_keys = keys.len();
                first_dirty = dirty.len();
                first_inst = instances.len();
                first_ent = entries.len();
            }
            assert!(st.submit(entries, instances, passes));
            let t_build_all = t1.elapsed();
            let t_force_d = t_force_end.saturating_duration_since(t1);
            let t_rest_d = t_build_all.saturating_sub(t_force_d);
            let t2 = std::time::Instant::now();
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu_live_probe") });
            st.prepare(&mut enc);
            drop(guard);
            let t_prep = t2.elapsed();
            let t3 = std::time::Instant::now();
            let sub = q.submit([enc.finish()]);
            d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            let t_wait = t3.elapsed();
            gpu_step_t.push(t_step.as_secs_f64() * 1000.0);
            gpu_build.push(t_build_all.as_secs_f64() * 1000.0);
            gpu_exec.push((t_prep + t_wait).as_secs_f64() * 1000.0);
            force_t.push(t_force_d.as_secs_f64() * 1000.0);
            rest_t.push(t_rest_d.as_secs_f64() * 1000.0);
            prep_t.push(t_prep.as_secs_f64() * 1000.0);
            wait_t.push(t_wait.as_secs_f64() * 1000.0);
            let frame_ms = (t_step + t_build_all + t_prep + t_wait).as_secs_f64() * 1000.0;
            eprintln!("frame {}: {:.2} ms (step {:.2} build {:.2} prep {:.2} wait {:.2})", fi, frame_ms,
                t_step.as_secs_f64() * 1000.0, t_build_all.as_secs_f64() * 1000.0,
                t_prep.as_secs_f64() * 1000.0, t_wait.as_secs_f64() * 1000.0);
            gpu_frame.push(frame_ms);
        }

        // ---- Конец мазка: одно чтение всех тронутых плиток в документ ----
        let t_fin = std::time::Instant::now();
        let fin = session.finish_live(&mut doc).expect("finish_live");
        let fin_ms = t_fin.elapsed().as_secs_f64() * 1000.0;
        let fin_keys: usize = fin.iter().map(|(_, k)| k.len()).sum();

        // ---- Прежний CPU-путь: шаг пластики + пересчёт затронутых плиток (с соседями) ----
        // Как в рабочей сборке: поле «линий» считает GPU-сервис paint-gpu-lineart.
        paint_gpu_lineart::set_current(&d, &q);
        let mut session_cpu = gpu_liquify::Session::new(d.clone(), q.clone(), &doc, vec![vec![0]], vec![0], 0, 0).expect("liquify session cpu");
        let (mut cpu_frame, mut cpu_step_t, mut cpu_render) = (Vec::new(), Vec::new(), Vec::new());
        let mut fx = 1400.0f32;
        for _ in 0..5 {
            let (pts, next_x) = frame_pts(fx);
            fx = next_x;
            let t0 = std::time::Instant::now();
            let changed = session_cpu.steps(&mut doc, &pts, radius, 0.5, 0.8, 0).expect("steps cpu");
            let t_step = t0.elapsed();
            let started = std::time::Instant::now();
            let mut keys: Vec<Key> = Vec::new();
            for (_, ks) in &changed {
                keys.extend(ks.iter().copied());
            }
            let mut expanded = keys.clone();
            for &(x, y) in &keys {
                for dy in -1..=1i32 {
                    for dx in -1..=1i32 {
                        if x + dx >= 0 && y + dy >= 0 && x + dx < tw && y + dy < th {
                            expanded.push((x + dx, y + dy));
                        }
                    }
                }
            }
            expanded.sort_unstable();
            expanded.dedup();
            if !expanded.is_empty() {
                let dr = doc.display_render_with(None);
                std::hint::black_box(doc.render_tiles_with(&expanded, &dr));
            }
            let t_render = started.elapsed();
            cpu_step_t.push(t_step.as_secs_f64() * 1000.0);
            cpu_render.push(t_render.as_secs_f64() * 1000.0);
            cpu_frame.push((t_step + t_render).as_secs_f64() * 1000.0);
        }
        paint_core::document::set_line_art_field_gpu(None);
        let gpu_p50 = med(&mut gpu_frame);
        let cpu_p50 = med(&mut cpu_frame);
        eprintln!("first frame: keys={} dirty={} instances={} entries={}", first_keys, first_dirty, first_inst, first_ent);
        eprintln!("finish_live (одно чтение в конце мазка): {:.2} мс, плиток={}", fin_ms, fin_keys);
        eprintln!("breakdown p50: rest {:.2} prep {:.2} wait {:.2}", med(&mut rest_t), med(&mut prep_t), med(&mut wait_t));
        eprintln!(
            "liquify 1000px + 4 слоя + CMYK/сетка/линии (2 шага/кадр):\n  GPU-показ: кадр p50 {:.2} мс (шаг {:.2} + сборка {:.2} + GPU {:.2}), худший {:.2}\n  CPU-путь:  кадр p50 {:.2} мс (шаг {:.2} + пересчёт {:.2}), худший {:.2}\n  ускорение по кадру: {:.1}x, на шаг: {:.1}x",
            gpu_p50,
            med(&mut gpu_step_t),
            med(&mut gpu_build),
            med(&mut gpu_exec),
            gpu_frame.iter().cloned().fold(0.0f64, f64::max),
            cpu_p50,
            med(&mut cpu_step_t),
            med(&mut cpu_render),
            cpu_frame.iter().cloned().fold(0.0f64, f64::max),
            cpu_p50 / gpu_p50.max(0.001),
            cpu_p50 / 2.0 / (gpu_p50 / 2.0).max(0.001),
        );
    }

    #[test]
    #[ignore]
    fn inspect_recovery_doc() {
        let path = std::path::Path::new(r"C:\Users\画画的\AppData\Roaming\GrazySAI\recovery\recovery-1dfc6b332c5au1885880505597954.sai2");
        let loaded = paint_formats::sai2_doc::load(path).expect("load recovery");
        println!("doc {}x{} layers={}", loaded.document.width, loaded.document.height, loaded.document.layers.len());
        fn walk(ls: &[paint_core::layer::Layer], depth: usize) {
            for l in ls {
                let mut tiles = 0usize;
                let mut nonzero = 0usize;
                for t in l.pixels.tiles.values() {
                    tiles += 1;
                    if t.0.iter().any(|p| p.iter().any(|c| *c != 0)) { nonzero += 1; }
                }
                println!("{}name={:?} uid={} vis={} op={} adj={} tiles={} nz={} style={} child={} clip={} mask={} effect={:?}",
                    "  ".repeat(depth), l.name, l.uid, l.visible, l.opacity, l.adjust.is_some(), tiles, nonzero, l.styles.is_some(), l.children.is_some(), l.clipping, l.mask.is_some(), l.effect.is_some());
                if let Some(a) = &l.adjust {
                    println!("{}   adjust={:?}", "  ".repeat(depth), a);
                }
                if let Some(ch) = &l.children { walk(ch, depth + 2); }
            }
        }
        walk(&loaded.document.layers, 0);
        let (_, stack, iso) = loaded.document.gpu_stack_with(None).expect("stack");
        println!("stack ops={} iso={iso}", stack.len());
        for (i, op) in stack.iter().enumerate() {
            println!("  op{i}: {}", match op {
                paint_core::document::GpuOp::Layer(l, m, o) => format!("Layer uid={} name={:?} mode={m:?} op={o} tiles={}", l.uid, l.name, l.pixels.tiles.len()),
                paint_core::document::GpuOp::Chroma { ca, .. } => format!("Chroma {:?}", ca),
                paint_core::document::GpuOp::Point { .. } => "Point".into(),
                paint_core::document::GpuOp::Brightness { .. } => "Brightness".into(),
                paint_core::document::GpuOp::Curves { .. } => "Curves".into(),
                paint_core::document::GpuOp::Cmyk(..) => "Cmyk".into(),
                paint_core::document::GpuOp::Halftone(..) => "Halftone".into(),
                paint_core::document::GpuOp::LineArt(..) => "LineArt".into(),
                paint_core::document::GpuOp::Details(..) => "Details".into(),
                paint_core::document::GpuOp::ClipGroup { .. } => "ClipGroup".into(),
            });
        }
        let r = loaded.document.display_render();
        let (w, h) = (loaded.document.width, loaded.document.height);
        let mut img = vec![255u8; (w * h * 4) as usize];
        for y in 0..w as i32 { for x in 0..((h + 63) / 64) as i32 { let _ = (x, y); } }
        let tw = (w as i32 + 63) / 64;
        let th = (h as i32 + 63) / 64;
        for ty in 0..th { for tx in 0..tw {
            let t = loaded.document.render_tile_with((tx, ty), &r);
            for py in 0..64i32 { for px in 0..64i32 {
                let gx = tx * 64 + px;
                let gy = ty * 64 + py;
                if gx >= w as i32 || gy >= h as i32 { continue; }
                let si = ((py * 64 + px) * 4) as usize;
                let di = ((gy as u32 * w + gx as u32) * 4) as usize;
                img[di..di + 4].copy_from_slice(&t[si..si + 4]);
            }}
        }}
        image::save_buffer(r"E:\000 app\GrazySAI\dist\_debug-recovery.png", &img, w, h, image::ColorType::Rgba8).expect("save png");
        println!("saved debug png");
    }

    #[test]
    #[ignore]
    fn repro_huge_stroke_on_recovery_doc() {
        use paint_core::{BrushParams, InputPoint, LiveStroke, Stroke};
        let Some((d, q)) = device() else { return };
        eprintln!("adapter max_binding={} max_buf={}", d.limits().max_storage_buffer_binding_size, d.limits().max_buffer_size);
        crate::gpu_tip::set_current(&d, &q);
        let path = std::path::Path::new(r"C:\Users\画画的\AppData\Roaming\GrazySAI\recovery\recovery-58506b326538u1885827051290626.sai2");
        let loaded = paint_formats::sai2_doc::load(path).expect("load recovery");
        let mut doc = loaded.document;
        doc.layers[0].pixels.tiles.clear();
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu state");
        let (_, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
        let paper = doc.canvas_paper_fx();
        let post = doc.gpu_live_post(true);
        assert!(st.ensure_atlas(doc_tile_count(&doc), atlas_resources(&stack)));
        st.step();
        st.set_params([1.0, 1.0, 1.0, 1.0], &stack, isolate, (3000, 3000), paper.as_ref(), post);
        drop(stack);
        let base_uid = doc.layers[0].uid;
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let mut displays: HashMap<(i32, i32), Arc<GpuTileInner>> = HashMap::new();
        for dy in 0..12 { for dx in 0..12 {
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            displays.insert((dx, dy), tex.inner());
        }}
        let read_tex = |inner: &GpuTileInner| -> Vec<u8> {
            let buf = d.create_buffer(&wgpu::BufferDescriptor { label: Some("huge_read"), size: 256 * 256 * 4, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.copy_texture_to_buffer(
                wgpu::ImageCopyTexture { texture: &inner.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(256) } },
                wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            );
            let sub = q.submit([enc.finish()]);
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            assert!(rx.recv().ok().and_then(|r| r.ok()).is_some(), "map read");
            let out = { slice.get_mapped_range().to_vec() };
            drop(slice);
            out
        };
        let mut bp = BrushParams::default();
        bp.size = 2400.0;
        bp.hardness = 0.5;
        bp.spacing = 0.1;
        bp.density = 1.0;
        bp.size_by_pressure = false;
        bp.density_by_pressure = false;
        let mut live = LiveStroke::new(vec![0], Stroke::new(bp), [30, 60, 200]);
        live.stroke.set_bounds(3000, 3000);
        paint_core::tip_gpu::set_live_preview(true);
        live.stroke.add_point(InputPoint { x: 1500.0, y: 1500.0, pressure: 1.0 });
        let keys = doc.live_update(&mut live);
        eprintln!("huge keys={} active={}", keys.len(), live.stroke.plain_vram_active());
        let cur: HashSet<Key> = keys.iter().copied().collect();
        let mut copies = Vec::new();
        for k in &cur {
            if let Some(slot) = st.ensure_preview_tile(base_uid, *k) { copies.push((*k, slot)); }
        }
        st.set_preview_copies(copies);
        let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
        let paper = doc.canvas_paper_fx();
        let post = doc.gpu_live_post(true);
        st.set_params(bg, &stack, isolate, (3000, 3000), paper.as_ref(), post);
        // dirty = все плитки документа (как при огромном отпечатке)
        let mut targets = Vec::new();
        for dy in 0..12i32 { for dx in 0..12i32 {
            let mut ks = Vec::new();
            for ky in dy * 4..dy * 4 + 4 { for kx in dx * 4..dx * 4 + 4 { if kx < 47 && ky < 47 { ks.push((kx, ky)); } } }
            targets.push((displays[&(dx, dy)].clone(), (dx, dy), ks));
        }}
        let t_fast = std::time::Instant::now();
        let fast = render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &cur, &cur);
        d.poll(wgpu::Maintain::Wait);
        eprintln!("fast={fast:?} cold_ms={:.2}", t_fast.elapsed().as_secs_f64() * 1000.0);
        let pick: Vec<(i32, i32)> = (0..12).step_by(3).flat_map(|y| (0..12).step_by(3).map(move |x| (x, y))).collect();
        let fast_snap: Vec<(i32, i32, Vec<u8>)> = pick.iter().map(|&p| (p.0, p.1, read_tex(&displays[&p]))).collect();
        let ok = if fast == Some(true) { true } else {
            st.set_preview_copies(Vec::new());
            let mut copies2 = Vec::new();
            for k in &cur {
                if let Some(slot) = st.ensure_preview_tile(base_uid, *k) { copies2.push((*k, slot)); }
            }
            st.set_preview_copies(copies2);
            render_live_chain(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &cur)
        };
        eprintln!("render ok={ok}");
        if fast == Some(true) {
            match render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &cur, &HashSet::new()) {
                Some(true) => {}
                _ => {}
            }
            d.poll(wgpu::Maintain::Wait);
            let t_warm = std::time::Instant::now();
            let _ = render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &cur, &HashSet::new());
            d.poll(wgpu::Maintain::Wait);
            eprintln!("fast warm_ms={:.2}", t_warm.elapsed().as_secs_f64() * 1000.0);
            let mut copies2 = Vec::new();
            for k in &cur {
                if let Some(slot) = st.ensure_preview_tile(base_uid, *k) { copies2.push((*k, slot)); }
            }
            st.set_preview_copies(copies2);
            let t_old = std::time::Instant::now();
            let old_ok = render_live_chain(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &cur);
            d.poll(wgpu::Maintain::Wait);
            eprintln!("old_ok={old_ok} old_ms={:.2}", t_old.elapsed().as_secs_f64() * 1000.0);
            let mut worst = 0i32;
            let mut over = 0usize;
            for (dx, dy, a) in &fast_snap {
                let b = read_tex(&displays[&(*dx, *dy)]);
                for i in 0..a.len() {
                    let d = (a[i] as i32 - b[i] as i32).abs();
                    if d > worst { worst = d; }
                    if d > 8 { over += 1; }
                }
            }
            eprintln!("fast_vs_old worst={worst} over8={over}");
        }
        let mut holes = 0usize;
        let mut checked = 0usize;
        let mut test_keys: Vec<Key> = cur.iter().copied().filter(|k| {
            let cx = k.0 * 64 + 32 - 1500;
            let cy = k.1 * 64 + 32 - 1500;
            cx * cx + cy * cy < 600 * 600
        }).collect();
        test_keys.sort_unstable();
        for k in test_keys.iter().step_by(5) {
            if k.0 < 0 || k.1 < 0 { continue; }
            let dk = (k.0 / 4, k.1 / 4);
            if !displays.contains_key(&dk) { continue; }
            let data = read_tex(&displays[&dk]);
            let ox = ((k.0 % 4) * 64) as usize;
            let oy = ((k.1 % 4) * 64) as usize;
            let mut nonwhite = 0usize;
            for y in 0..64 { for x in 0..64 {
                let i = ((oy + y) * 256 + ox + x) * 4;
                if data[i] != 255 || data[i + 1] != 255 || data[i + 2] != 255 { nonwhite += 1; }
            }}
            checked += 1;
            if nonwhite == 0 { holes += 1; }
        }
        println!("checked {checked} holes {holes}");
    }

    #[test]
    #[ignore]
    fn repro_huge_multiframe_fast_vs_old() {
        use paint_core::adjust::ChromaticAberration;
        use paint_core::layer::Layer;
        use paint_core::{BrushParams, InputPoint, LiveStroke, Stroke};
        let Some((d, q)) = device() else { return };
        crate::gpu_tip::set_current(&d, &q);
        let mut doc = Document::new(3000, 3000);
        doc.layers.clear();
        doc.layers.push(Layer::new("paint"));
        let mut ch = Layer::new("chroma");
        let ca = ChromaticAberration { strength: 100.0, edge_sharpen: 100.0, angle: 62.0, corner_boost: 85.0, dynamic_blur: 94.0 };
        ch.adjust = Some(Adjust::ChromaticAberration(ca));
        doc.layers.push(ch);
        let base_uid = doc.layers[0].uid;
        let post = doc.gpu_live_post(true);
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu state");
        {
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
            assert!(st.ensure_atlas(doc_tile_count(&doc), atlas_resources(&stack)));
            st.step();
            let paper = doc.canvas_paper_fx();
            st.set_params(bg, &stack, isolate, (3000, 3000), paper.as_ref(), post);
        }
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let mut displays: HashMap<(i32, i32), Arc<GpuTileInner>> = HashMap::new();
        let mut full_displays: HashMap<(i32, i32), Arc<GpuTileInner>> = HashMap::new();
        for dy in 4..8 { for dx in 4..8 {
            let tex = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile");
            displays.insert((dx, dy), tex.inner());
            let tex2 = st.new_display_tile(&blank, egui::TextureOptions::NEAREST).expect("display tile full");
            full_displays.insert((dx, dy), tex2.inner());
        }}
        let read_one = |inner: &GpuTileInner| -> Vec<u8> {
            let buf = d.create_buffer(&wgpu::BufferDescriptor { label: Some("mf_read"), size: 256 * 256 * 4, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.copy_texture_to_buffer(
                wgpu::ImageCopyTexture { texture: &inner.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(256) } },
                wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            );
            let sub = q.submit([enc.finish()]);
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            assert!(rx.recv().ok().and_then(|r| r.ok()).is_some(), "map read");
            let out = { slice.get_mapped_range().to_vec() };
            drop(slice);
            out
        };
        let mut bp = BrushParams::default();
        bp.size = 2400.0;
        bp.hardness = 0.5;
        bp.spacing = 0.1;
        bp.density = 1.0;
        bp.size_by_pressure = false;
        bp.density_by_pressure = false;
        let mut live = LiveStroke::new(vec![0], Stroke::new(bp), [220, 80, 60]);
        live.stroke.set_bounds(3000, 3000);
        paint_core::tip_gpu::set_live_preview(true);
        // Сначала синий круг, отпускаем перо (как у пользователя перед красным).
        {
            let mut blue = LiveStroke::new(vec![0], Stroke::new(bp.clone()), [40, 90, 220]);
            blue.stroke.set_bounds(3000, 3000);
            for i in 0..6 {
                blue.stroke.add_point(InputPoint { x: 1100.0 + i as f32 * 40.0, y: 1500.0 + i as f32 * 20.0, pressure: 1.0 });
                let _ = doc.live_update(&mut blue);
            }
            let fin = doc.live_finish(blue);
            for k in &fin {
                if let Some(t) = doc.layers[0].pixels.tiles.get(k) {
                    st.force_tile(base_uid, *k, Some(t));
                }
            }
            st.chroma_cache_reset();
            let (bg2, stack2, isolate2) = doc.gpu_stack_with(None).expect("stack");
            let paper2 = doc.canvas_paper_fx();
            st.set_params(bg2, &stack2, isolate2, (3000, 3000), paper2.as_ref(), post);
            let mut init_targets = Vec::new();
            for dy in 4..8i32 { for dx in 4..8i32 {
                let ks: Vec<Key> = (0..4i32).flat_map(|j| (0..4i32).map(move |i| (dx * 4 + i, dy * 4 + j))).collect();
                init_targets.push((displays[&(dx, dy)].clone(), (dx, dy), ks));
            }}
            st.set_preview_copies(Vec::new());
            let empty_keys = HashSet::new();
            assert!(render_live_chain(&mut st, &doc, &stack2, 0, &init_targets, None, &empty_keys));
            d.poll(wgpu::Maintain::Wait);
            st.chroma_cache_reset();
        }
        let mut all: HashSet<Key> = HashSet::new();
        let reach = ca.reach();
        let pick: Vec<(i32, i32)> = (4..8i32).flat_map(|y| (4..8i32).map(move |x| (x, y))).collect();
        for i in 0..8 {
            let t = i as f32 / 7.0;
            live.stroke.add_point(InputPoint { x: 1400.0 + t * 1400.0, y: 1300.0 + t * 1400.0, pressure: 1.0 });
            let keys = doc.live_update(&mut live);
            let cur: HashSet<Key> = keys.iter().copied().collect();
            all.extend(keys.iter().copied());
            eprintln!("mf frame {i}: keys={} mask_tiles={} vram={}", cur.len(), live.stroke.mask.tiles.len(), live.stroke.plain_vram_active());
            if cur.is_empty() { continue; }
            st.step();
            let mut copies = Vec::new();
            for k in &cur {
                if let Some(slot) = st.ensure_preview_tile(base_uid, *k) { copies.push((*k, slot)); }
            }
            let mut dirty_keys: HashSet<Key> = HashSet::new();
            for &k in &cur {
                dirty_keys.insert(k);
                if let Some(b) = live.stroke.live_tile_bbox(k) {
                    let gx0 = k.0 * 64 + b[0] - reach;
                    let gx1 = k.0 * 64 + b[1] + reach;
                    let gy0 = k.1 * 64 + b[2] - reach;
                    let gy1 = k.1 * 64 + b[3] + reach;
                    for ty in gy0.div_euclid(64).max(0)..=gy1.div_euclid(64).min(46) {
                        for tx in gx0.div_euclid(64).max(0)..=gx1.div_euclid(64).min(46) {
                            dirty_keys.insert((tx, ty));
                        }
                    }
                }
            }
            let mut targets = Vec::new();
            for dy in 4..8i32 { for dx in 4..8i32 {
                let mut ks: Vec<Key> = dirty_keys.iter().copied().filter(|k| k.0 >= 0 && k.0 < 48 && k.1 >= 0 && k.1 < 48 && k.0 / 4 == dx && k.1 / 4 == dy).collect();
                ks.sort_unstable();
                if !ks.is_empty() { targets.push((displays[&(dx, dy)].clone(), (dx, dy), ks)); }
            }}
            st.set_preview_copies(copies.clone());
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
            let paper = doc.canvas_paper_fx();
            st.set_params(bg, &stack, isolate, (3000, 3000), paper.as_ref(), post);
            let fast = render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &all, &cur);
            d.poll(wgpu::Maintain::Wait);
            let fast_snap: Vec<Vec<u8>> = pick.iter().map(|p| read_one(&displays[p])).collect();
            let mut copies2 = Vec::new();
            for k in &cur {
                if let Some(slot) = st.ensure_preview_tile(base_uid, *k) { copies2.push((*k, slot)); }
            }
            st.set_preview_copies(copies2);
            let mut full_targets = Vec::new();
            for &(dx, dy) in &pick {
                let ks: Vec<Key> = (0..4i32).flat_map(|j| (0..4i32).map(move |i| (dx * 4 + i, dy * 4 + j))).collect();
                full_targets.push((full_displays[&(dx, dy)].clone(), (dx, dy), ks));
            }
            let old_ok = render_live_chain(&mut st, &doc, &stack, 0, &full_targets, Some(base_uid), &all);
            d.poll(wgpu::Maintain::Wait);
            let mut worst = 0i32;
            let mut over = 0usize;
            let mut nonwhite_fast = 0usize;
            for (pi, p) in pick.iter().enumerate() {
                let b = read_one(&displays[p]);
                let full = read_one(&full_displays[p]);
                nonwhite_fast += b.chunks_exact(4).filter(|q| q[0] < 250 || q[1] < 250 || q[2] < 250 || q[3] > 5).count();
                for j in 0..b.len() {
                    let dd = (fast_snap[pi][j] as i32 - full[j] as i32).abs();
                    if dd > worst { worst = dd; }
                    if dd > 8 { over += 1; }
                }
            }
            eprintln!("mf frame {i}: fast={fast:?} old={old_ok} worst={worst} over8={over} colored={nonwhite_fast}");
            assert_eq!(fast, Some(true), "fast failed frame {i}");
            assert_eq!(over, 0, "fast differs from FULL old frame {i}: worst={worst}");
            assert!(old_ok);
            assert!(nonwhite_fast > 0, "frame {i} produced empty preview");
        }
        paint_core::tip_gpu::set_live_preview(false);
        let fin = doc.live_finish(live);
        // Сверяем закоммиченные пиксели с чистым CPU-мазком тех же точек.
        {
            let mut refd = Document::new(3000, 3000);
            refd.layers.clear();
            refd.layers.push(Layer::new("paint"));
            let mut b2 = LiveStroke::new(vec![0], Stroke::new(bp.clone()), [40, 90, 220]);
            b2.stroke.set_bounds(3000, 3000);
            for i in 0..6 {
                b2.stroke.add_point(InputPoint { x: 1100.0 + i as f32 * 40.0, y: 1500.0 + i as f32 * 20.0, pressure: 1.0 });
                let _ = refd.live_update(&mut b2);
            }
            let _ = refd.live_finish(b2);
            let mut r2 = LiveStroke::new(vec![0], Stroke::new(bp.clone()), [220, 80, 60]);
            r2.stroke.set_bounds(3000, 3000);
            for i in 0..8 {
                let t = i as f32 / 7.0;
                r2.stroke.add_point(InputPoint { x: 1400.0 + t * 1400.0, y: 1300.0 + t * 1400.0, pressure: 1.0 });
                let _ = refd.live_update(&mut r2);
            }
            let _ = refd.live_finish(r2);
            let mut diff_tiles = 0usize;
            let mut worst = 0i32;
            let mut empty_bad = 0usize;
            for k in &fin {
                let a = doc.layers[0].pixels.tiles.get(k);
                let b = refd.layers[0].pixels.tiles.get(k);
                let nonzero_a = a.is_some_and(|t| t.0.iter().any(|p| *p != [0; 4]));
                let nonzero_b = b.is_some_and(|t| t.0.iter().any(|p| *p != [0; 4]));
                if nonzero_a != nonzero_b { empty_bad += 1; }
                match (a, b) {
                    (Some(x), Some(y)) => {
                        let mut td = 0i32;
                        for i in 0..x.0.len() { for c in 0..4 { td = td.max((x.0[i][c] as i32 - y.0[i][c] as i32).abs()); } }
                        if td > 64 { diff_tiles += 1; }
                        worst = worst.max(td);
                    }
                    (None, None) => {}
                    _ => diff_tiles += 1,
                }
            }
            eprintln!("finish check: fin={} diff_tiles={} empty_bad={} worst={}", fin.len(), diff_tiles, empty_bad, worst);
            assert_eq!(empty_bad, 0, "committed stroke has empty tiles where CPU has paint");
            assert_eq!(diff_tiles, 0, "committed stroke differs from CPU: worst={worst}");
        }
    }

    #[test]
    #[ignore]
    fn repro_levels_fast_vs_chain() {
        use paint_core::adjust::ChromaticAberration;
        use paint_core::layer::Layer;
        use paint_core::{BrushParams, InputPoint, LiveStroke, Stroke};
        let Some((d, q)) = device() else { return };
        crate::gpu_tip::set_current(&d, &q);
        for level in 1u32..=1 {
            let mut doc = Document::new(3000, 3000);
            doc.layers.clear();
            doc.layers.push(Layer::new("paint"));
            let mut ch = Layer::new("chroma");
            let ca = ChromaticAberration { strength: 100.0, edge_sharpen: 100.0, angle: 62.0, corner_boost: 85.0, dynamic_blur: 94.0 };
            ch.adjust = Some(Adjust::ChromaticAberration(ca));
            doc.layers.push(ch);
            let base_uid = doc.layers[0].uid;
            let post = doc.gpu_live_post(true);
            let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
            let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu state");
            {
                let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
                assert!(st.ensure_atlas(doc_tile_count(&doc), atlas_resources(&stack)));
                st.step();
                let paper = doc.canvas_paper_fx();
                st.set_params(bg, &stack, isolate, (3000, 3000), paper.as_ref(), post);
            }
            let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
            let mut displays: HashMap<(i32, i32), Arc<GpuTileInner>> = HashMap::new();
            let mut full_displays: HashMap<(i32, i32), Arc<GpuTileInner>> = HashMap::new();
            let pick: Vec<(i32, i32)> = (0..4i32).flat_map(|y| (0..4i32).map(move |x| (x, y))).collect();
            for &(dx, dy) in &pick {
                displays.insert((dx, dy), st.new_display_tile(&blank, egui::TextureOptions::NEAREST).unwrap().inner());
                full_displays.insert((dx, dy), st.new_display_tile(&blank, egui::TextureOptions::NEAREST).unwrap().inner());
            }
            let read_one = |inner: &GpuTileInner| -> Vec<u8> {
                let buf = d.create_buffer(&wgpu::BufferDescriptor { label: Some("lvl_read"), size: 256 * 256 * 4, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                enc.copy_texture_to_buffer(
                    wgpu::ImageCopyTexture { texture: &inner.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(256) } },
                    wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
                );
                let sub = q.submit([enc.finish()]);
                let slice = buf.slice(..);
                let (tx, rx) = std::sync::mpsc::channel();
                slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
                d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
                assert!(rx.recv().ok().and_then(|r| r.ok()).is_some(), "map read");
                let out = { slice.get_mapped_range().to_vec() };
                drop(slice);
                out
            };
            let mut bp = BrushParams::default();
            bp.size = 2400.0;
            bp.hardness = 0.5;
            bp.spacing = 0.1;
            bp.density = 1.0;
            bp.size_by_pressure = false;
            bp.density_by_pressure = false;
            paint_core::tip_gpu::set_live_preview(true);
            let per = (4usize << level) as i32;
            {
                let mut blue = LiveStroke::new(vec![0], Stroke::new(bp.clone()), [40, 90, 220]);
                blue.stroke.set_bounds(3000, 3000);
                for i in 0..6 {
                    blue.stroke.add_point(InputPoint { x: 1100.0 + i as f32 * 40.0, y: 1500.0 + i as f32 * 20.0, pressure: 1.0 });
                    let _ = doc.live_update(&mut blue);
                }
                let fin = doc.live_finish(blue);
                for k in &fin {
                    if let Some(t) = doc.layers[0].pixels.tiles.get(k) { st.force_tile(base_uid, *k, Some(t)); }
                }
                st.chroma_cache_reset();
                let (bg2, stack2, isolate2) = doc.gpu_stack_with(None).expect("stack");
                let paper2 = doc.canvas_paper_fx();
                st.set_params(bg2, &stack2, isolate2, (3000, 3000), paper2.as_ref(), post);
                let mut init_targets = Vec::new();
                for &(dx, dy) in &pick {
                    let ks: Vec<Key> = (0..per).flat_map(|j| (0..per).map(move |i| (dx * per + i, dy * per + j))).collect();
                    init_targets.push((displays[&(dx, dy)].clone(), (dx, dy), ks));
                }
                st.set_preview_copies(Vec::new());
                let empty_keys = HashSet::new();
                assert!(render_live_chain(&mut st, &doc, &stack2, level, &init_targets, None, &empty_keys));
                d.poll(wgpu::Maintain::Wait);
                st.chroma_cache_reset();
            }
            let mut live = LiveStroke::new(vec![0], Stroke::new(bp.clone()), [220, 80, 60]);
            live.stroke.set_bounds(3000, 3000);
            let mut all: HashSet<Key> = HashSet::new();
            let reach = ca.reach();
            for i in 0..8 {
                let t = i as f32 / 7.0;
                live.stroke.add_point(InputPoint { x: 1400.0 + t * 1400.0, y: 1300.0 + t * 1400.0, pressure: 1.0 });
                let keys = doc.live_update(&mut live);
                let cur: HashSet<Key> = keys.iter().copied().collect();
                all.extend(keys.iter().copied());
                if cur.is_empty() { continue; }
                st.step();
                let mut copies = Vec::new();
                for k in &cur { if let Some(slot) = st.ensure_preview_tile(base_uid, *k) { copies.push((*k, slot)); } }
                // Та же логика, что main::invalidate: расширяем bbox и раскладываем по экранным плиткам уровня.
                let mut dirty_keys: HashSet<Key> = HashSet::new();
                for &k in &cur {
                    dirty_keys.insert(k);
                    if let Some(b) = live.stroke.live_tile_bbox(k) {
                        let gx0 = k.0 * 64 + b[0] - reach; let gx1 = k.0 * 64 + b[1] + reach;
                        let gy0 = k.1 * 64 + b[2] - reach; let gy1 = k.1 * 64 + b[3] + reach;
                        for ty in gy0.div_euclid(64).max(0)..=gy1.div_euclid(64).min(46) {
                            for tx in gx0.div_euclid(64).max(0)..=gx1.div_euclid(64).min(46) { dirty_keys.insert((tx, ty)); }
                        }
                    }
                }
                let mut targets = Vec::new();
                for &(dx, dy) in &pick {
                    let mut ks: Vec<Key> = dirty_keys.iter().copied().filter(|k| k.0 / per == dx && k.1 / per == dy).collect();
                    ks.sort_unstable();
                    if !ks.is_empty() { targets.push((displays[&(dx, dy)].clone(), (dx, dy), ks)); }
                }
                st.set_preview_copies(copies);
                let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
                let paper = doc.canvas_paper_fx();
                st.set_params(bg, &stack, isolate, (3000, 3000), paper.as_ref(), post);
                let fast = render_live_chroma_fast(&mut st, &doc, &stack, level, &targets, Some(base_uid), &all, &cur);
                d.poll(wgpu::Maintain::Wait);
                let fast_snap: Vec<Vec<u8>> = pick.iter().map(|p| read_one(&displays[p])).collect();
                let mut copies2 = Vec::new();
                for k in &cur { if let Some(slot) = st.ensure_preview_tile(base_uid, *k) { copies2.push((*k, slot)); } }
                st.set_preview_copies(copies2);
                let mut full_targets = Vec::new();
                for &(dx, dy) in &pick {
                    let ks: Vec<Key> = (0..per).flat_map(|j| (0..per).map(move |i| (dx * per + i, dy * per + j))).collect();
                    full_targets.push((full_displays[&(dx, dy)].clone(), (dx, dy), ks));
                }
                let old_ok = render_live_chain(&mut st, &doc, &stack, level, &full_targets, Some(base_uid), &all);
                d.poll(wgpu::Maintain::Wait);
                let mut worst = 0i32;
                let mut over = 0usize;
                let mut nonwhite = 0usize;
                for (pi, p) in pick.iter().enumerate() {
                    let b = read_one(&displays[p]);
                    let full = read_one(&full_displays[p]);
                    nonwhite += b.chunks_exact(4).filter(|q| q[0] < 250 || q[1] < 250 || q[2] < 250 || q[3] > 5).count();
                    for j in 0..b.len() {
                        let dd = (fast_snap[pi][j] as i32 - full[j] as i32).abs();
                        if dd > worst { worst = dd; }
                        if dd > 8 { over += 1; }
                    }
                }
                eprintln!("lvl {level} frame {i}: fast={fast:?} old={old_ok} worst={worst} over8={over} colored={nonwhite}");
                assert_eq!(fast, Some(true), "level {level} frame {i} fast failed");
                assert!(old_ok);
                assert_eq!(over, 0, "level {level} frame {i} fast differs from full old: worst={worst}");
            }
            paint_core::tip_gpu::set_live_preview(false);
        }
    }

    #[test]
    #[ignore]
    fn repro_mixing_chroma_fast_vs_full() {
        use paint_core::adjust::ChromaticAberration;
        use paint_core::layer::Layer;
        use paint_core::mix::MixParams;
        use paint_core::{BrushParams, InputPoint, LiveStroke, Stroke};
        let Some((d, q)) = device() else { return };
        crate::gpu_tip::set_current(&d, &q);
        let mut doc = Document::new(3000, 3000);
        doc.layers.clear();
        doc.layers.push(Layer::new("paint"));
        let mut ch = Layer::new("chroma");
        let ca = ChromaticAberration { strength: 100.0, edge_sharpen: 100.0, angle: 62.0, corner_boost: 85.0, dynamic_blur: 94.0 };
        ch.adjust = Some(Adjust::ChromaticAberration(ca));
        doc.layers.push(ch);
        let base_uid = doc.layers[0].uid;
        let post = doc.gpu_live_post(true);
        let renderer = Arc::new(egui::epaint::mutex::RwLock::new(egui_wgpu::Renderer::new(&d, wgpu::TextureFormat::Rgba8UnormSrgb, None, 1, false)));
        let mut st = GpuState::new(d.clone(), q.clone(), renderer).expect("gpu state");
        {
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
            assert!(st.ensure_atlas(doc_tile_count(&doc), atlas_resources(&stack)));
            st.step();
            let paper = doc.canvas_paper_fx();
            st.set_params(bg, &stack, isolate, (3000, 3000), paper.as_ref(), post);
        }
        let blank = vec![egui::Color32::TRANSPARENT; 256 * 256];
        let mut displays: HashMap<(i32, i32), Arc<GpuTileInner>> = HashMap::new();
        let mut full_displays: HashMap<(i32, i32), Arc<GpuTileInner>> = HashMap::new();
        let pick: Vec<(i32, i32)> = (4..8i32).flat_map(|y| (4..8i32).map(move |x| (x, y))).collect();
        for dy in 0..12 {
            for dx in 0..12 {
                displays.insert((dx, dy), st.new_display_tile(&blank, egui::TextureOptions::NEAREST).unwrap().inner());
            }
        }
        for &(dx, dy) in &pick {
            full_displays.insert((dx, dy), st.new_display_tile(&blank, egui::TextureOptions::NEAREST).unwrap().inner());
        }
        let read_one = |inner: &GpuTileInner| -> Vec<u8> {
            let buf = d.create_buffer(&wgpu::BufferDescriptor { label: Some("mix_read"), size: 256 * 256 * 4, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let mut enc = d.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            enc.copy_texture_to_buffer(
                wgpu::ImageCopyTexture { texture: &inner.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(256) } },
                wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            );
            let sub = q.submit([enc.finish()]);
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            d.poll(wgpu::Maintain::WaitForSubmissionIndex(sub));
            assert!(rx.recv().ok().and_then(|r| r.ok()).is_some(), "map read");
            let out = { slice.get_mapped_range().to_vec() };
            drop(slice);
            out
        };
        let mut bp = BrushParams::default();
        bp.size = 600.0;
        bp.hardness = 0.6;
        bp.spacing = 0.03;
        bp.density = 1.0;
        bp.size_by_pressure = true;
        bp.density_by_pressure = true;
        bp.mix = Some(MixParams::new(0.0, 0.01, 0.0));
        paint_core::tip_gpu::set_live_preview(true);
        // Синий штрих смешивающей кистью, фиксируем (как у пользователя).
        {
            let mut blue = LiveStroke::new(vec![0], Stroke::new(bp.clone()), [40, 90, 220]);
            blue.stroke.set_bounds(3000, 3000);
            for i in 0..12 {
                blue.stroke.add_point(InputPoint { x: 1050.0 + i as f32 * 12.0, y: 1500.0 + i as f32 * 6.0, pressure: 1.0 });
                let _ = doc.live_update(&mut blue);
            }
            let fin = doc.live_finish(blue);
            for k in &fin { if let Some(t) = doc.layers[0].pixels.tiles.get(k) { st.force_tile(base_uid, *k, Some(t)); } }
            st.chroma_cache_reset();
            let (bg2, stack2, isolate2) = doc.gpu_stack_with(None).expect("stack");
            let paper2 = doc.canvas_paper_fx();
            st.set_params(bg2, &stack2, isolate2, (3000, 3000), paper2.as_ref(), post);
            let mut init_targets = Vec::new();
            for &(dx, dy) in &pick {
                let ks: Vec<Key> = (0..4i32).flat_map(|j| (0..4i32).map(move |i| (dx * 4 + i, dy * 4 + j))).collect();
                init_targets.push((displays[&(dx, dy)].clone(), (dx, dy), ks));
            }
            st.set_preview_copies(Vec::new());
            let empty_keys = HashSet::new();
            assert!(render_live_chain(&mut st, &doc, &stack2, 0, &init_targets, None, &empty_keys));
            d.poll(wgpu::Maintain::Wait);
            st.chroma_cache_reset();
        }
        let mut live = LiveStroke::new(vec![0], Stroke::new(bp.clone()), [220, 80, 60]);
        live.stroke.set_bounds(3000, 3000);
        let reach = ca.reach();
        for i in 0..10 {
            let t = i as f32 / 9.0;
            let mut frame_keys: HashSet<Key> = HashSet::new();
            let mut layer_keys: HashSet<Key> = HashSet::new();
            for j in 0..6 {
                let tt = t + j as f32 / 9.0 / 6.0;
                live.stroke.add_point(InputPoint { x: 1400.0 + tt * 600.0, y: 1300.0 + tt * 500.0, pressure: 1.0 });
                let k = doc.live_update(&mut live);
                layer_keys.extend(k.iter().copied());
                frame_keys.extend(k.iter().copied());
            }
            assert!(live.stroke.mixed_live_active(), "frame {i}: mixed live preview must stay active");
            let preview_all: HashSet<Key> = live.stroke.mixed_live_keys().into_iter().collect();
            if frame_keys.is_empty() { continue; }
            let mut mask_n = 0usize;
            let mut cpu_alpha = 0usize;
            let mut mask_but_empty = 0usize;
            let mut max_a = 0u16;
            for k in &frame_keys {
                let m = live.stroke.mask.tiles.get(k).map_or(false, |m| m.0.iter().any(|v| *v != 0));
                let a = doc.layers[0].pixels.tiles.get(k).map_or(0, |t| t.0.iter().map(|p| p[3]).max().unwrap_or(0));
                if m { mask_n += 1; }
                if a > 0 { cpu_alpha += 1; }
                if m && a == 0 { mask_but_empty += 1; }
                max_a = max_a.max(a);
            }
            // Сверка: то, что реально лежит в GPU-плитках vram, против того, что live-путь
            // успел выгрузить в CPU-плитки слоя (именно их забирает gpu_live_sync).
            let mut gpu_missing_cpu = 0usize;
            let mut gpu_diff_tiles = 0usize;
            let mut gpu_worst = 0i32;
            let mut vr_tiles: HashMap<Key, paint_core::tile::Tile<paint_core::pixel::Px>> = HashMap::new();
            if let Some(gpu) = paint_core::tip_gpu::get() {
                let ks: Vec<Key> = preview_all.iter().copied().collect();
                let flags = vec![false; ks.len()];
                assert!(gpu.vram_flush(&ks, &flags, &mut vr_tiles), "read vram paint for reference");
                for k in &frame_keys {
                    let Some(gt) = vr_tiles.get(k) else { gpu_missing_cpu += 1; continue };
                    let ga = gt.0.iter().map(|p| p[3]).max().unwrap_or(0);
                    match doc.layers[0].pixels.tiles.get(k) {
                        None => if ga > 0 { gpu_missing_cpu += 1; gpu_diff_tiles += 1; gpu_worst = gpu_worst.max(ga as i32); },
                        Some(ct) => {
                            let mut d = 0i32;
                            for (a, b) in gt.0.iter().zip(ct.0.iter()) {
                                for ch in 0..4 { d = d.max((a[ch] as i32 - b[ch] as i32).abs()); }
                            }
                            if d > 16 { gpu_diff_tiles += 1; gpu_worst = gpu_worst.max(d); }
                        }
                    }
                }
            }
            st.step();
            // Как main::gpu_live_sync при живом смешивающем штрихе: берём `paint` прямо из
            // видеопамяти в preview-слоты атласа, без возврата плиток на CPU.
            let mut n_forced = 0usize;
            let mut copies: Vec<(Key, u32)> = Vec::new();
            for k in &frame_keys {
                assert!(preview_all.contains(k), "frame key {k:?} missing from preview_all");
                if let Some(slot) = st.ensure_preview_tile(base_uid, *k) {
                    copies.push((*k, slot));
                    n_forced += 1;
                }
            }
            let preview_changed: HashSet<Key> = frame_keys.clone();
            // dirty-расширение как live_spatial_keys (для mixing mask может быть пуст, тогда полная плитка).
            let mut dirty_keys: HashSet<Key> = HashSet::new();
            for &k in &frame_keys {
                let mut any = false;
                let (mut minx, mut maxx, mut miny, mut maxy) = (63, 0, 63, 0);
                if let Some(m) = live.stroke.mask.tiles.get(&k) {
                    for py in 0..64i32 { for px in 0..64i32 {
                        if m.0[(py * 64 + px) as usize] != 0 { any = true; minx = minx.min(px); maxx = maxx.max(px); miny = miny.min(py); maxy = maxy.max(py); }
                    }}
                }
                if !any { minx = 0; maxx = 63; miny = 0; maxy = 63; }
                let gx0 = k.0 * 64 + minx - reach; let gx1 = k.0 * 64 + maxx + reach;
                let gy0 = k.1 * 64 + miny - reach; let gy1 = k.1 * 64 + maxy + reach;
                for ty in gy0.div_euclid(64).max(0)..=gy1.div_euclid(64).min(46) {
                    for tx in gx0.div_euclid(64).max(0)..=gx1.div_euclid(64).min(46) { dirty_keys.insert((tx, ty)); }
                }
            }
            let mut targets = Vec::new();
            for dy in 0..12 {
                for dx in 0..12 {
                    let mut ks: Vec<Key> = dirty_keys.iter().copied().filter(|k| k.0 / 4 == dx && k.1 / 4 == dy).collect();
                    ks.sort_unstable();
                    if !ks.is_empty() { targets.push((displays[&(dx, dy)].clone(), (dx, dy), ks)); }
                }
            }
            let n_target_tiles: usize = targets.iter().map(|t| t.2.len()).sum();
            st.set_preview_copies(copies.clone());
            let (bg, stack, isolate) = doc.gpu_stack_with(None).expect("stack");
            let paper = doc.canvas_paper_fx();
            st.set_params(bg, &stack, isolate, (3000, 3000), paper.as_ref(), post);
            let empty_keys = HashSet::new();
            let t_fast = std::time::Instant::now();
            let fast = render_live_chroma_fast(&mut st, &doc, &stack, 0, &targets, Some(base_uid), &preview_all, &preview_changed);
            d.poll(wgpu::Maintain::Wait);
            let fast_ms = t_fast.elapsed().as_secs_f64() * 1000.0;
            let fast_snap: Vec<Vec<u8>> = pick.iter().map(|p| read_one(&displays[p])).collect();
            // Полный эталон: заливаем в атлас ВСЕ актуальные плитки слоя из видеопамяти
            // (paint) и не тронутые штрихом CPU-плитки.
            for k in &preview_all {
                if let Some(t) = vr_tiles.get(k) {
                    st.force_tile(base_uid, *k, Some(t));
                } else if let Some(t) = doc.layers[0].pixels.tiles.get(k) {
                    st.force_tile(base_uid, *k, Some(t));
                }
            }
            let mut full_targets = Vec::new();
            for &(dx, dy) in &pick {
                let ks: Vec<Key> = (0..4i32).flat_map(|j| (0..4i32).map(move |i| (dx * 4 + i, dy * 4 + j))).collect();
                full_targets.push((full_displays[&(dx, dy)].clone(), (dx, dy), ks));
            }
            let old_ok = render_live_chain(&mut st, &doc, &stack, 0, &full_targets, None, &empty_keys);
            d.poll(wgpu::Maintain::Wait);
            let mut worst = 0i32;
            let mut over = 0usize;
            let mut nonwhite = 0usize;
            let mut blocks_diff = 0usize;
            for (pi, p) in pick.iter().enumerate() {
                let b = read_one(&displays[p]);
                let full = read_one(&full_displays[p]);
                nonwhite += b.chunks_exact(4).filter(|q| q[0] < 250 || q[1] < 250 || q[2] < 250 || q[3] > 5).count();
                let mut bdiff = 0i32;
                for j in 0..b.len() {
                    let dd = (fast_snap[pi][j] as i32 - full[j] as i32).abs();
                    bdiff = bdiff.max(dd);
                    if dd > worst { worst = dd; }
                    if dd > 8 { over += 1; }
                }
                if bdiff > 8 { blocks_diff += 1; }
            }
            eprintln!("mix frame {i}: keys={} layer_keys={} preview_all={} extra=0 preview_slots={} targets={} target_tiles={n_target_tiles} mask_n={mask_n} cpu_alpha={cpu_alpha} mask_empty={mask_but_empty} max_a={max_a} gpu_missing_cpu={gpu_missing_cpu} gpu_diff_tiles={gpu_diff_tiles} gpu_worst={gpu_worst} fast={fast:?} fast_ms={fast_ms:.2} old={old_ok} worst={worst} over8={over} diff_displays={blocks_diff} colored={nonwhite}", frame_keys.len(), layer_keys.len(), preview_all.len(), n_forced, targets.len());
            assert_eq!(fast, Some(true), "mix frame {i} fast failed");
            assert!(old_ok);
            assert_eq!(over, 0, "mix frame {i} fast differs from full current: worst={worst}");
        }
        let fin = doc.live_finish(live);
        assert!(!fin.is_empty(), "live_finish returned no changed tiles");
        assert!(fin.iter().any(|k| doc.layers[0].pixels.tiles.get(k).is_some_and(|t| t.0.iter().any(|p| p[3] > 0))), "finished mixing stroke did not reach CPU tiles");
        paint_core::tip_gpu::set_live_preview(false);
    }
}
