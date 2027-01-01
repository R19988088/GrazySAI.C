//! Параметры и вычисления коррекций C3, которых нет в SAI/PSD: CMYK, «线条强化»
//! (Line Art), «网点» (Halftone) и «Хроматическая аберрация». Формулы перенесены из C3
//! (`C2AdjustmentShaders.metal`) — это те же проходы, что C3 считает на GPU.

use crate::adjust::{ChromaticAberration, ColorBalance};
use crate::pixel::{from_f32, ONE as PX_ONE};
use crate::tile::TILE;

/// C3 «Хроматическая аберрация» по готовому полю соседей (как `webApplyChromaticAberration`).
/// `padded` — предумноженное сведение стопки под слоем с запасом `pad` вокруг плитки `key`.
/// `canvas` — размер холста; выборка за краем повторяет крайний пиксель, как в C3.
#[allow(clippy::too_many_arguments)]
pub fn chromatic_apply(
    out: &mut [[f32; 4]],
    padded: &[[f32; 4]],
    pw: usize,
    pad: usize,
    key: (i32, i32),
    canvas: (i32, i32),
    paper: [f32; 3],
    ca: &ChromaticAberration,
) {
    let ph = padded.len() / pw;
    let (kx, ky) = (key.0 * TILE, key.1 * TILE);
    let (cw, ch) = (canvas.0, canvas.1);
    let strength = ca.strength.clamp(0.0, 100.0);
    if strength <= 1e-6 {
        return;
    }
    let edge_sharpen = ca.edge_sharpen.clamp(0.0, 100.0) / 100.0;
    let angle = ca.angle * std::f32::consts::PI / 180.0;
    let corner_boost = ca.corner_boost.clamp(0.0, 500.0) / 500.0;
    let dynamic_blur = ca.dynamic_blur.clamp(0.0, 100.0) / 100.0;
    let (cos, sin) = (angle.cos(), angle.sin());
    let base_offset = (strength / 100.0 * 48.0).max(0.25);
    let lum = [0.299f32, 0.587, 0.114];
    let cwm1 = cw.max(1) - 1;
    let chm1 = ch.max(1) - 1;
    let half_min = cw.min(ch).max(1) as f32 * 0.5;
    let has_edge = edge_sharpen > 1e-6;
    let has_corner = corner_boost > 0.0;
    let has_blur = dynamic_blur > 1e-6;
    let fixed_dx = (cos * base_offset).round() as i32;
    let fixed_dy = (sin * base_offset).round() as i32;

    // Частый случай (по умолчанию включены только сила/угол): три выборки на точку
    // с постоянным сдвигом. Без замыканий, границ и ветвлений внутри цикла.
    if !has_edge && !has_corner && !has_blur {
        let n = pw * ph;
        let mut sr = vec![paper[0]; n * 2 + 1];
        let mut sg = vec![paper[1]; n * 2 + 1];
        let mut sb = vec![paper[2]; n * 2 + 1];
        for i in 0..n {
            let p = padded[i];
            let a = p[3];
            if a > 1e-6 {
                if a == 1.0 {
                    sr[i] = p[0];
                    sg[i] = p[1];
                    sb[i] = p[2];
                } else {
                    sr[i] = p[0] / a;
                    sg[i] = p[1] / a;
                    sb[i] = p[2] / a;
                }
            } else {
                sr[i] = paper[0];
                sg[i] = paper[1];
                sb[i] = paper[2];
            }
        }
        // Куда смотрит выборка из каждой колонки/строки плитки (край холста
        // повторяет крайний пиксель, как в `sample`).
        let col_map = |cx: i32| -> usize {
            let p = cx - kx + pad as i32;
            if p >= 0 && (p as usize) < pw { p as usize } else { n }
        };
        let row_map = |cy: i32| -> usize {
            let p = cy - ky + pad as i32;
            if p >= 0 && (p as usize) < ph { p as usize * pw } else { n }
        };
        let col_c: Vec<usize> = (0..TILE as i32).map(|x| col_map(kx + x)).collect();
        let col_r: Vec<usize> = (0..TILE as i32).map(|x| col_map((kx + x + fixed_dx).clamp(0, cwm1))).collect();
        let col_b: Vec<usize> = (0..TILE as i32).map(|x| col_map((kx + x - fixed_dx).clamp(0, cwm1))).collect();
        let row_r: Vec<usize> = (0..TILE as i32).map(|y| row_map((ky + y + fixed_dy).clamp(0, chm1))).collect();
        let row_b: Vec<usize> = (0..TILE as i32).map(|y| row_map((ky + y - fixed_dy).clamp(0, chm1))).collect();
        for y in 0..TILE as usize {
            let ic = row_map(ky + y as i32);
            let ir = row_r[y];
            let ib = row_b[y];
            let row = y * TILE as usize;
            for x in 0..TILE as usize {
                let i = row + x;
                let alpha = out[i][3];
                if alpha <= 0.0 {
                    continue;
                }
                let r = sr[ir + col_r[x]];
                let g = sg[ic + col_c[x]];
                let b = sb[ib + col_b[x]];
                out[i] = [r * alpha, g * alpha, b * alpha, alpha];
            }
        }
        return;
    }

    // Прямые цвета всех точек с запасом считаются один раз: иначе каждая выборка
    // (а их до десятков на точку) делила бы три канала на альфу.
    let mut straight = vec![paper; padded.len()];
    for (dst, p) in straight.iter_mut().zip(padded.iter()) {
        if p[3] > 1e-6 {
            *dst = [p[0] / p[3], p[1] / p[3], p[2] / p[3]];
        }
    }
    let sample = |ax: i32, ay: i32| -> [f32; 3] {
        let x = ax.clamp(0, cwm1);
        let y = ay.clamp(0, chm1);
        let px = (x + pad as i32 - kx) as usize;
        let py = (y + pad as i32 - ky) as usize;
        if px >= pw || py >= ph {
            return paper;
        }
        straight[py * pw + px]
    };
    for y in 0..TILE as i32 {
        for x in 0..TILE as i32 {
            let i = y as usize * TILE as usize + x as usize;
            let alpha = out[i][3];
            if alpha <= 0.0 {
                continue;
            }
            let ax = kx + x;
            let ay = ky + y;
            let base = sample(ax, ay);
            let (dx, dy);
            if has_edge || has_corner {
                let center_luma = base[0] * lum[0] + base[1] * lum[1] + base[2] * lum[2];
                let mut edge_mask = 0.0;
                if has_edge {
                    let l = sample(ax - 1, ay);
                    let r = sample(ax + 1, ay);
                    let u = sample(ax, ay - 1);
                    let d = sample(ax, ay + 1);
                    let gx = (r[0] * lum[0] + r[1] * lum[1] + r[2] * lum[2] - (l[0] * lum[0] + l[1] * lum[1] + l[2] * lum[2])).abs();
                    let gy = (d[0] * lum[0] + d[1] * lum[1] + d[2] * lum[2] - (u[0] * lum[0] + u[1] * lum[1] + u[2] * lum[2])).abs();
                    edge_mask = ((gx + gy) * 1.75).clamp(0.0, 1.0);
                }
                let mut offset_scale = 1.0 + edge_mask * edge_sharpen * 1.5;
                if has_corner {
                    let edge_distance = ax.min(ay).min((cw - 1 - ax).max(0)).min((ch - 1 - ay).max(0));
                    let edge_t = 1.0 - (edge_distance as f32 / half_min).clamp(0.0, 1.0);
                    let edge_norm = edge_t * edge_t * (3.0 - 2.0 * edge_t);
                    offset_scale += edge_norm * corner_boost * 5.25;
                }
                dx = (cos * base_offset * offset_scale).round() as i32;
                dy = (sin * base_offset * offset_scale).round() as i32;
            } else {
                dx = fixed_dx;
                dy = fixed_dy;
            }
            let (rx, ry) = (ax + dx, ay + dy);
            let (bx, by) = (ax - dx, ay - dy);
            let rgb;
            if !has_blur {
                rgb = [sample(rx, ry)[0], base[1], sample(bx, by)[2]];
            } else {
                let center_luma = base[0] * lum[0] + base[1] * lum[1] + base[2] * lum[2];
                let highlight = ((center_luma - 0.55) / 0.45).clamp(0.0, 1.0);
                let highlight = highlight * highlight * (3.0 - 2.0 * highlight);
                let blur_radius = base_offset * dynamic_blur * (0.35 + highlight * 1.85);
                if blur_radius <= 0.45 {
                    rgb = [sample(rx, ry)[0], base[1], sample(bx, by)[2]];
                } else {
                    let bdx = (cos * blur_radius).round() as i32;
                    let bdy = (sin * blur_radius).round() as i32;
                    let tap = |cx: i32, cy: i32, ch: usize| -> f32 {
                        sample(cx, cy)[ch] * 0.4
                            + sample(cx + bdx, cy + bdy)[ch] * 0.22
                            + sample(cx - bdx, cy - bdy)[ch] * 0.22
                            + sample(cx + bdx * 2, cy + bdy * 2)[ch] * 0.08
                            + sample(cx - bdx * 2, cy - bdy * 2)[ch] * 0.08
                    };
                    let r = tap(rx, ry, 0);
                    let b = tap(bx, by, 2);
                    let g_blur = tap(ax, ay, 1);
                    let mix = (dynamic_blur * (0.15 + highlight * 0.4)).clamp(0.0, 1.0);
                    let g = base[1] + (g_blur - base[1]) * mix;
                    rgb = [r, g, b];
                }
            }
            out[i] = [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha];
        }
    }
}

/// Поле «Детали» для одной плитки: `[micro, clarity, structure, 0]` по яркости.
/// Поле не зависит от пяти параметров коррекции — его можно кэшировать и переиспользовать
/// при перетаскивании ползунков (как общее поле `Field` в PhotoCraft).
/// `padded` — предумноженное сведение стопки под слоем с запасом `pad` вокруг плитки `key`.
/// Плоскость яркости буфера с запасом: крайние пиксели холста повторяются, прозрачные
/// заменяются яркостью бумаги. Готовится один раз на плитку; и видеокарта, и процессор
/// дальше читают только эту плоскость (вчетверо меньше байт, чем RGBA).
#[allow(clippy::too_many_arguments)]
pub fn details_build_luma(
    padded: &[[f32; 4]],
    pw: usize,
    pad: usize,
    key: (i32, i32),
    canvas: (i32, i32),
    paper: [f32; 3],
) -> Vec<f32> {
    let ph_buf = padded.len() / pw.max(1);
    let (kx, ky) = (key.0 * TILE, key.1 * TILE);
    let (cw, ch) = (canvas.0.max(1), canvas.1.max(1));
    let pad_i = pad as i32;
    let paper_luma = paper[0] * 0.2126 + paper[1] * 0.7152 + paper[2] * 0.0722;
    let mut py = vec![0.0f32; pw * ph_buf];
    for y in 0..ph_buf {
        let ay = (ky + y as i32 - pad_i).clamp(0, ch - 1);
        let ly = ay - ky + pad_i;
        let row = y * pw;
        for x in 0..pw {
            let ax = (kx + x as i32 - pad_i).clamp(0, cw - 1);
            let lx = ax - kx + pad_i;
            let v = if lx >= 0 && ly >= 0 && (lx as usize) < pw && (ly as usize) < ph_buf {
                let c = padded[ly as usize * pw + lx as usize];
                if c[3] <= 1e-6 {
                    paper_luma
                } else {
                    let inv = 1.0 / c[3];
                    (c[0] * inv) * 0.2126 + (c[1] * inv) * 0.7152 + (c[2] * inv) * 0.0722
                }
            } else {
                paper_luma
            };
            py[row + x] = v;
        }
    }
    py
}

/// Яркостные размытия по уже готовой плоскости с запасом: `[micro, clarity, structure, emboss]`.
/// Emboss — высотное освещение по соседним значениям micro-размытия (тот же рельеф, что в C3).
/// Не зависит от шести параметров коррекции и от прозрачности центра (её проверяет combine).
pub fn details_field_from_luma(luma_plane: &[f32], pw: usize, pad: usize, canvas: (i32, i32)) -> Vec<[f32; 4]> {
    let (cw, ch) = (canvas.0.max(1), canvas.1.max(1));
    let (clarity_r, structure_r) = crate::adjust::details_radii((cw, ch));
    let far_clarity = crate::adjust::details_far_radius(clarity_r) as isize;
    let far_structure = crate::adjust::details_far_radius(structure_r) as isize;
    let cr = clarity_r as isize;
    let sr = structure_r as isize;
    let micro_at = |qx: isize, qy: isize| -> f32 {
        let at = |dx: isize, dy: isize| luma_plane[(qy + dy) as usize * pw + (qx + dx) as usize];
        let row = |dy: isize| at(-1, dy) + 2.0 * at(0, dy) + at(1, dy);
        (row(-1) + 2.0 * row(0) + row(1)) * 0.0625
    };
    let mut out = vec![[0.0f32; 4]; TILE as usize * TILE as usize];
    for ty in 0..TILE as usize {
        for tx in 0..TILE as usize {
            let i = ty * TILE as usize + tx;
            let cx = tx + pad;
            let cy = ty + pad;
            let at = |dx: isize, dy: isize| luma_plane[(cy as isize + dy) as usize * pw + (cx as isize + dx) as usize];
            let micro = micro_at(cx as isize, cy as isize);
            let emboss = emboss_lighting(
                micro_at(cx as isize - 1, cy as isize),
                micro_at(cx as isize + 1, cy as isize),
                micro_at(cx as isize, cy as isize - 1),
                micro_at(cx as isize, cy as isize + 1),
            );
            let blur = |r: isize, f: isize| -> f32 {
                let mut s = at(0, 0) * 0.2;
                s += (at(r, 0) + at(-r, 0) + at(0, r) + at(0, -r)) * 0.1;
                s += (at(r, r) + at(r, -r) + at(-r, r) + at(-r, -r)) * 0.065;
                s += (at(f, 0) + at(-f, 0) + at(0, f) + at(0, -f)) * 0.055;
                s += (at(f, f) + at(f, -f) + at(-f, f) + at(-f, -f)) * 0.03;
                s * (1.0 / 1.2)
            };
            let clarity = blur(cr, far_clarity);
            let structure = blur(sr, far_structure);
            out[i] = [micro, clarity, structure, emboss];
        }
    }
    out
}

/// Emboss gain at `emboss = 100`.
pub const EMBOSS_GAIN: f32 = 0.55;
const EMBOSS_SLOPE: f32 = 4.0;
const EMBOSS_LIGHT_TILT: f32 = 0.8;
const EMBOSS_CORE: f32 = 0.002;
const SHARP_CAP: f32 = 0.15;

#[inline]
pub fn soft_coring(d: f32, tau: f32) -> f32 {
    let ad = d.abs();
    if ad <= tau {
        d * ad / (2.0 * tau)
    } else {
        d.signum() * (ad - 0.5 * tau)
    }
}

/// Height-based normal lighting for emboss: slopes facing the top light are lit, downward
/// slopes shaded; flat areas give exactly zero. Mirrors PhotoCraft `emboss_lighting`.
#[inline]
pub fn emboss_lighting(h_left: f32, h_right: f32, h_top: f32, h_bottom: f32) -> f32 {
    let dx = (h_right - h_left) * EMBOSS_SLOPE;
    let dy = (h_bottom - h_top) * EMBOSS_SLOPE;
    let inv_len = 1.0 / (dx * dx + dy * dy + 1.0).sqrt();
    let light_len = (EMBOSS_LIGHT_TILT * EMBOSS_LIGHT_TILT + 1.0).sqrt();
    let dot = (dy * EMBOSS_LIGHT_TILT + 1.0) * inv_len / light_len;
    soft_coring(dot - 1.0 / light_len, EMBOSS_CORE)
}

#[inline]
pub fn emboss_delta(lighting: f32, amount: f32) -> f32 {
    (amount * EMBOSS_GAIN * lighting).clamp(-SHARP_CAP, SHARP_CAP)
}

/// Поле «Детали» для одной плитки по RGBA-буферу с запасом (удобная обёртка для тестов/CPU).
#[allow(clippy::too_many_arguments)]
pub fn details_build_field(
    padded: &[[f32; 4]],
    pw: usize,
    pad: usize,
    key: (i32, i32),
    canvas: (i32, i32),
    paper: [f32; 3],
) -> Vec<[f32; 4]> {
    let luma = details_build_luma(padded, pw, pad, key, canvas, paper);
    details_field_from_luma(&luma, pw, pad, canvas)
}

/// Точечная часть «Деталей»: применить параметры к пикселям плитки, используя заранее
/// посчитанное поле `[micro, clarity, structure, emboss]`. Цветовые отношения сохраняются
/// единым множителем яркости; прозрачные пиксели не меняются.
pub fn details_combine_tile(
    out: &mut [[f32; 4]],
    base_tile: &[[f32; 4]],
    field: &[[f32; 4]],
    key: (i32, i32),
    canvas: (i32, i32),
    p: &crate::adjust::Details,
) {
    if p.is_identity() {
        out.copy_from_slice(base_tile);
        return;
    }
    let (kx, ky) = (key.0 * TILE, key.1 * TILE);
    let (cw, ch) = (canvas.0.max(1), canvas.1.max(1));
    let sharpness = p.sharpness.clamp(-100.0, 100.0) / 100.0;
    let clarity = p.clarity.clamp(-100.0, 100.0) / 100.0;
    let dehaze = p.dehaze.clamp(-100.0, 100.0) / 100.0;
    let structure = p.structure.clamp(-100.0, 100.0) / 100.0;
    let center_amount = p.center.clamp(-100.0, 100.0) / 100.0;
    let emboss_amount = p.emboss.clamp(-100.0, 100.0) / 100.0;
    let needs_micro = p.needs_micro();
    let needs_clarity = p.needs_clarity();
    let needs_structure = p.needs_structure();
    let sharp_k = sharpness * 0.55;
    let clarity_coef = clarity * 0.7 + dehaze * 0.18;
    let structure_coef = structure * 0.95 + dehaze * 0.24;
    let dehaze_k = dehaze * 0.22;
    let center_k = center_amount * 0.9;
    let emboss_k = emboss_amount * EMBOSS_GAIN;
    let has_dehaze = dehaze.abs() > 1e-6;
    let has_center = center_amount.abs() > 1e-6;
    let w = cw as f32;
    let h = ch as f32;
    let hc = w * 0.5;
    let vc = h * 0.5;
    let inv_max = 1.0 / (hc * hc + vc * vc).sqrt().max(1.0);
    const TAU: f32 = 0.004;
    // Частый случай (ползунки по умолчанию и большинство промежуточных): без резкости,
    // тумана и веса центра — нет ветвлений и квадратного корня на пиксель. Emboss входит
    // в быстрый SSE-путь отдельным слагаемым.
    if !needs_micro && !has_dehaze && !has_center {
        #[cfg(target_arch = "x86_64")]
        if details_combine_fast_sse(
            out,
            base_tile,
            field,
            clarity_coef,
            structure_coef,
            emboss_k,
            needs_clarity,
            needs_structure,
        ) {
            return;
        }
        for i in 0..TILE as usize * TILE as usize {
            details_combine_pixel(
                &mut out[i],
                base_tile[i],
                field[i],
                clarity_coef,
                structure_coef,
                emboss_k,
                needs_clarity,
                needs_structure,
            );
        }
        return;
    }
    for ty in 0..TILE as usize {
        for tx in 0..TILE as usize {
            let i = ty * TILE as usize + tx;
            let cpx = base_tile[i];
            let alpha = cpx[3];
            if alpha <= 1e-6 {
                out[i] = cpx;
                continue;
            }
            let inv = 1.0 / alpha;
            let base = [cpx[0] * inv, cpx[1] * inv, cpx[2] * inv];
            let base_luma = base[0] * 0.2126 + base[1] * 0.7152 + base[2] * 0.0722;
            let f = field[i];
            let sharp_delta = if needs_micro {
                let d = base_luma - f[0];
                let ad = d.abs();
                let cor = if ad <= TAU { d * ad / (2.0 * TAU) } else { d.signum() * (ad - 0.5 * TAU) };
                (sharp_k * cor).clamp(-0.15, 0.15)
            } else {
                0.0
            };
            let clarity_detail = if needs_clarity { base_luma - f[1] } else { 0.0 };
            let structure_detail = if needs_structure { base_luma - f[2] } else { 0.0 };
            let center_detail = if has_center {
                let dx = (kx + tx as i32) as f32 + 0.5 - hc;
                let dy = (ky + ty as i32) as f32 + 0.5 - vc;
                let center_dist = (dx * dx + dy * dy).sqrt() * inv_max;
                let t = ((center_dist - 0.18) * (1.0 / 0.82)).clamp(0.0, 1.0);
                let center_mask = 1.0 - t * t * (3.0 - 2.0 * t);
                clarity_detail * center_k * (2.0 * center_mask - 1.0)
            } else {
                0.0
            };
            let dehaze_lift = if has_dehaze { dehaze_k * (0.6 - base_luma) } else { 0.0 };
            let emboss_lift = (emboss_k * f[3]).clamp(-0.15, 0.15);
            let luma_delta = clarity_detail * clarity_coef + structure_detail * structure_coef;
            let target = (base_luma + sharp_delta + luma_delta + center_detail + dehaze_lift + emboss_lift).clamp(0.0, 1.0);
            let rgb = if base_luma <= 1e-4 {
                let d = target - base_luma;
                [(base[0] + d).clamp(0.0, 1.0), (base[1] + d).clamp(0.0, 1.0), (base[2] + d).clamp(0.0, 1.0)]
            } else {
                let max_c = base[0].max(base[1]).max(base[2]);
                let k_max = if max_c > 1e-6 { 1.0 / max_c } else { 1e6 };
                let k = (target / base_luma).clamp(0.0, k_max);
                [base[0] * k, base[1] * k, base[2] * k]
            };
            out[i] = [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha];
        }
    }
}

#[inline]
fn details_combine_pixel(
    out: &mut [f32; 4],
    cpx: [f32; 4],
    f: [f32; 4],
    clarity_coef: f32,
    structure_coef: f32,
    emboss_k: f32,
    needs_clarity: bool,
    needs_structure: bool,
) {
    let alpha = cpx[3];
    if alpha <= 1e-6 {
        *out = cpx;
        return;
    }
    let inv = 1.0 / alpha;
    let base = [cpx[0] * inv, cpx[1] * inv, cpx[2] * inv];
    let base_luma = base[0] * 0.2126 + base[1] * 0.7152 + base[2] * 0.0722;
    let clarity_detail = if needs_clarity { base_luma - f[1] } else { 0.0 };
    let structure_detail = if needs_structure { base_luma - f[2] } else { 0.0 };
    let emboss_lift = (emboss_k * f[3]).clamp(-0.15, 0.15);
    let target = (base_luma + clarity_detail * clarity_coef + structure_detail * structure_coef + emboss_lift).clamp(0.0, 1.0);
    let rgb = if base_luma <= 1e-4 {
        let d = target - base_luma;
        [(base[0] + d).clamp(0.0, 1.0), (base[1] + d).clamp(0.0, 1.0), (base[2] + d).clamp(0.0, 1.0)]
    } else {
        let max_c = base[0].max(base[1]).max(base[2]);
        let k_max = if max_c > 1e-6 { 1.0 / max_c } else { 1e6 };
        let k = (target / base_luma).clamp(0.0, k_max);
        [base[0] * k, base[1] * k, base[2] * k]
    };
    *out = [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha];
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn details_combine_fast_sse(
    out: &mut [[f32; 4]],
    base_tile: &[[f32; 4]],
    field: &[[f32; 4]],
    clarity_coef: f32,
    structure_coef: f32,
    emboss_k: f32,
    needs_clarity: bool,
    needs_structure: bool,
) -> bool {
    use std::arch::x86_64::*;
    let n = TILE as usize * TILE as usize;
    debug_assert!(base_tile.len() >= n && field.len() >= n && out.len() >= n);
    let (cc, sc, ek, zero, one, ones, eps_luma, eps_c, kc, kg, kb, cap0, cap1) = unsafe {
        (
            _mm_set1_ps(clarity_coef),
            _mm_set1_ps(structure_coef),
            _mm_set1_ps(emboss_k),
            _mm_setzero_ps(),
            _mm_set1_ps(1.0),
            _mm_set1_ps(1.0),
            _mm_set1_ps(1e-4),
            _mm_set1_ps(1e-6),
            _mm_set1_ps(0.2126),
            _mm_set1_ps(0.7152),
            _mm_set1_ps(0.0722),
            _mm_set1_ps(-0.15),
            _mm_set1_ps(0.15),
        )
    };
    let bp = base_tile.as_ptr() as *const f32;
    let fp = field.as_ptr() as *const f32;
    let op = out.as_mut_ptr() as *mut f32;
    let mut i = 0usize;
    while i < n {
        unsafe {
            let x0 = _mm_loadu_ps(bp.add(i * 4));
            let x1 = _mm_loadu_ps(bp.add(i * 4 + 4));
            let x2 = _mm_loadu_ps(bp.add(i * 4 + 8));
            let x3 = _mm_loadu_ps(bp.add(i * 4 + 12));
            let t0 = _mm_shuffle_ps::<0x44>(x0, x1);
            let t1 = _mm_shuffle_ps::<0xEE>(x0, x1);
            let t2 = _mm_shuffle_ps::<0x44>(x2, x3);
            let t3 = _mm_shuffle_ps::<0xEE>(x2, x3);
            let r = _mm_shuffle_ps::<0x88>(t0, t2);
            let g = _mm_shuffle_ps::<0xDD>(t0, t2);
            let b = _mm_shuffle_ps::<0x88>(t1, t3);
            let a = _mm_shuffle_ps::<0xDD>(t1, t3);
            let luma = _mm_add_ps(_mm_add_ps(_mm_mul_ps(r, kc), _mm_mul_ps(g, kg)), _mm_mul_ps(b, kb));
            let max_c = _mm_max_ps(_mm_max_ps(r, g), b);
            let ok = _mm_movemask_ps(_mm_cmpeq_ps(a, ones)) == 0xF
                && _mm_movemask_ps(_mm_cmpgt_ps(luma, eps_luma)) == 0xF
                && _mm_movemask_ps(_mm_cmpgt_ps(max_c, eps_c)) == 0xF;
            if ok {
                let f0 = _mm_loadu_ps(fp.add(i * 4));
                let f1 = _mm_loadu_ps(fp.add(i * 4 + 4));
                let f2 = _mm_loadu_ps(fp.add(i * 4 + 8));
                let f3 = _mm_loadu_ps(fp.add(i * 4 + 12));
                let q0 = _mm_shuffle_ps::<0x44>(f0, f1);
                let q1 = _mm_shuffle_ps::<0xEE>(f0, f1);
                let q2 = _mm_shuffle_ps::<0x44>(f2, f3);
                let q3 = _mm_shuffle_ps::<0xEE>(f2, f3);
                let fc = _mm_shuffle_ps::<0xDD>(q0, q2);
                let fs = _mm_shuffle_ps::<0x88>(q1, q3);
                let fe = _mm_shuffle_ps::<0xDD>(q1, q3);
                let cd = if needs_clarity { _mm_sub_ps(luma, fc) } else { zero };
                let sd = if needs_structure { _mm_sub_ps(luma, fs) } else { zero };
                let ev = _mm_min_ps(cap1, _mm_max_ps(cap0, _mm_mul_ps(fe, ek)));
                let mut target = _mm_add_ps(_mm_add_ps(_mm_add_ps(luma, _mm_mul_ps(cd, cc)), _mm_mul_ps(sd, sc)), ev);
                target = _mm_max_ps(zero, _mm_min_ps(one, target));
                let kmax = _mm_div_ps(ones, max_c);
                let mut k = _mm_div_ps(target, luma);
                k = _mm_min_ps(kmax, _mm_max_ps(zero, k));
                let rr = _mm_mul_ps(r, k);
                let gg = _mm_mul_ps(g, k);
                let bb = _mm_mul_ps(b, k);
                // Обратная упаковка SoA -> AoS (альфа = 1).
                let u0 = _mm_shuffle_ps::<0x44>(rr, gg);
                let u1 = _mm_shuffle_ps::<0xEE>(rr, gg);
                let u2 = _mm_shuffle_ps::<0x44>(bb, one);
                let u3 = _mm_shuffle_ps::<0xEE>(bb, one);
                let o0 = _mm_shuffle_ps::<0x88>(u0, u2);
                let o1 = _mm_shuffle_ps::<0xDD>(u0, u2);
                let o2 = _mm_shuffle_ps::<0x88>(u1, u3);
                let o3 = _mm_shuffle_ps::<0xDD>(u1, u3);
                _mm_storeu_ps(op.add(i * 4), o0);
                _mm_storeu_ps(op.add(i * 4 + 4), o1);
                _mm_storeu_ps(op.add(i * 4 + 8), o2);
                _mm_storeu_ps(op.add(i * 4 + 12), o3);
            } else {
                for k in 0..4 {
                    details_combine_pixel(
                        &mut out[i + k],
                        base_tile[i + k],
                        field[i + k],
                        clarity_coef,
                        structure_coef,
                        emboss_k,
                        needs_clarity,
                        needs_structure,
                    );
                }
            }
        }
        i += 4;
    }
    true
}

/// C3 «Детали»: коррекция только яркости с сохранением цветовых отношений.
/// `padded` — предумноженное сведение стопки под слоем с запасом `pad` вокруг плитки `key`.
/// `canvas` — размер холста; выборки за краем повторяют крайний пиксель, как в C3.
#[allow(clippy::too_many_arguments)]
pub fn details_apply(
    out: &mut [[f32; 4]],
    padded: &[[f32; 4]],
    pw: usize,
    pad: usize,
    key: (i32, i32),
    canvas: (i32, i32),
    paper: [f32; 3],
    p: &crate::adjust::Details,
) {
    if p.is_identity() {
        return;
    }
    let field = details_build_field(padded, pw, pad, key, canvas, paper);
    let mut base = vec![[0.0f32; 4]; TILE as usize * TILE as usize];
    for ty in 0..TILE as usize {
        let row = (ty + pad) * pw + pad;
        base[ty * TILE as usize..(ty + 1) * TILE as usize].copy_from_slice(&padded[row..row + TILE as usize]);
    }
    details_combine_tile(out, &base, &field, key, canvas, p);
}

/// «Цветовой баланс» по буферу плитки (предумноженные точки).
pub fn color_balance_apply(cb: &ColorBalance, buf: &mut [[f32; 4]]) {
    for p in buf.iter_mut() {
        if p[3] <= 0.0 {
            continue;
        }
        let a = p[3];
        let c = cb.apply_rgb([p[0] / a, p[1] / a, p[2] / a]);
        *p = [c[0] * a, c[1] * a, c[2] * a, a];
    }
}

/// Форма растровой точки в «网点».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HalftoneShape {
    Round,
    Diamond,
    Ellipse,
    Square,
    Cross,
    Line,
}

impl HalftoneShape {
    pub const ALL: [HalftoneShape; 6] =
        [HalftoneShape::Round, HalftoneShape::Diamond, HalftoneShape::Ellipse, HalftoneShape::Square, HalftoneShape::Cross, HalftoneShape::Line];

    /// Название для списка в окне настроек.
    pub fn label(self) -> &'static str {
        match self {
            HalftoneShape::Round => "Круг",
            HalftoneShape::Diamond => "Ромб",
            HalftoneShape::Ellipse => "Эллипс",
            HalftoneShape::Square => "Прямоугольник",
            HalftoneShape::Cross => "Крест",
            HalftoneShape::Line => "Линия",
        }
    }

    /// Как C3 пишет форму в SSSP.
    pub fn c3_name(self) -> &'static str {
        match self {
            HalftoneShape::Round => "round",
            HalftoneShape::Diamond => "diamond",
            HalftoneShape::Ellipse => "ellipse",
            HalftoneShape::Square => "square",
            HalftoneShape::Cross => "cross",
            HalftoneShape::Line => "line",
        }
    }

    pub fn from_c3(name: &str) -> HalftoneShape {
        match name {
            "square" => HalftoneShape::Square,
            "line" => HalftoneShape::Line,
            "ellipse" => HalftoneShape::Ellipse,
            "diamond" => HalftoneShape::Diamond,
            "cross" => HalftoneShape::Cross,
            _ => HalftoneShape::Round,
        }
    }

    pub fn from_index(i: i64) -> HalftoneShape {
        match i {
            1 => HalftoneShape::Diamond,
            2 => HalftoneShape::Ellipse,
            3 => HalftoneShape::Square,
            4 => HalftoneShape::Cross,
            5 => HalftoneShape::Line,
            _ => HalftoneShape::Round,
        }
    }

    pub fn index(self) -> i64 {
        match self {
            HalftoneShape::Round => 0,
            HalftoneShape::Diamond => 1,
            HalftoneShape::Ellipse => 2,
            HalftoneShape::Square => 3,
            HalftoneShape::Cross => 4,
            HalftoneShape::Line => 5,
        }
    }
}

/// Как чернила «线条强化» ложатся на рисунок.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineArtBlend {
    Normal,
    Multiply,
    Screen,
    Overlay,
}

impl LineArtBlend {
    pub const ALL: [LineArtBlend; 4] = [LineArtBlend::Normal, LineArtBlend::Multiply, LineArtBlend::Screen, LineArtBlend::Overlay];

    pub fn label(self) -> &'static str {
        match self {
            LineArtBlend::Normal => "Обычный",
            LineArtBlend::Multiply => "Умножение",
            LineArtBlend::Screen => "Экран",
            LineArtBlend::Overlay => "Перекрытие",
        }
    }

    pub fn c3_name(self) -> &'static str {
        match self {
            LineArtBlend::Normal => "normal",
            LineArtBlend::Multiply => "multiply",
            LineArtBlend::Screen => "screen",
            LineArtBlend::Overlay => "overlay",
        }
    }

    pub fn from_c3(name: &str) -> LineArtBlend {
        match name {
            "multiply" => LineArtBlend::Multiply,
            "screen" => LineArtBlend::Screen,
            "overlay" => LineArtBlend::Overlay,
            _ => LineArtBlend::Normal,
        }
    }

    pub fn from_index(i: i64) -> LineArtBlend {
        match i {
            1 => LineArtBlend::Multiply,
            2 => LineArtBlend::Screen,
            3 => LineArtBlend::Overlay,
            _ => LineArtBlend::Normal,
        }
    }

    pub fn index(self) -> i64 {
        match self {
            LineArtBlend::Normal => 0,
            LineArtBlend::Multiply => 1,
            LineArtBlend::Screen => 2,
            LineArtBlend::Overlay => 3,
        }
    }
}

/// CMYK-печать: четыре растровые сетки с разными углами, как в C3.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CmykScreen {
    /// Сторона ячейки в пикселях (C3: 2..96).
    pub dot_size: f32,
    /// Базовый угол сетки.
    pub angle: f32,
    /// Сила голубой / пурпурной / жёлтой / чёрной краски в процентах (-100..100).
    pub cyan: f32,
    pub magenta: f32,
    pub yellow: f32,
    pub black: f32,
}

impl Default for CmykScreen {
    fn default() -> Self {
        Self { dot_size: 82.0, angle: 15.0, cyan: 0.0, magenta: 0.0, yellow: 0.0, black: 0.0 }
    }
}

/// «线条强化»: чернила вдоль краёв рисунка снизу.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineArt {
    pub intensity: f32,
    pub sharpness: f32,
    pub thickness: f32,
    pub shadows: f32,
    pub midtones: f32,
    pub highlights: f32,
    pub color: [u8; 3],
    pub blend: LineArtBlend,
}

impl Default for LineArt {
    fn default() -> Self {
        // Значения C3 для нового слоя; их же C3 пишет в SSSP.
        Self {
            intensity: 100.0,
            sharpness: 100.0,
            thickness: 13.0,
            shadows: 24.0,
            midtones: 32.0,
            highlights: 90.0,
            color: [0, 0, 0],
            blend: LineArtBlend::Multiply,
        }
    }
}

/// «网点»: одна сетка на тон или по сетке на канал.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Halftone {
    /// Период сетки в пикселях.
    pub size: f32,
    pub angle: f32,
    pub density: f32,
    pub contrast: f32,
    pub brightness: f32,
    pub jitter: f32,
    pub shape: HalftoneShape,
    pub color: bool,
    pub preserve_white: bool,
    /// Порог белого и чёрного в процентах: концы тонального диапазона печатаются как бумага/краска.
    pub white: f32,
    pub black: f32,
}

impl Default for Halftone {
    fn default() -> Self {
        Self {
            // C3 по умолчанию: frequency 32 → ячейка 180 / 32 = 5.625 px.
            size: 180.0 / 32.0,
            angle: 45.0,
            density: 50.0,
            contrast: 0.0,
            brightness: 0.0,
            jitter: 0.0,
            shape: HalftoneShape::Round,
            color: false,
            preserve_white: true,
            white: 0.0,
            black: 0.0,
        }
    }
}

const PI: f32 = 3.141_592_7;

/// sin/cos по углу с маленьким кэшем на поток: в сетках угол один на проход, а точек —
/// тысячи; сам `sin_cos` стоит дороже всей остальной точки.
fn sin_cos_deg(degrees: f32) -> (f32, f32) {
    sin_cos_rad(degrees * PI / 180.0)
}

fn sin_cos_rad(radians: f32) -> (f32, f32) {
    struct Cache {
        slots: [(u32, f32, f32); 8],
        next: usize,
    }
    thread_local! {
        static CACHE: std::cell::RefCell<Cache> = const { std::cell::RefCell::new(Cache { slots: [(u32::MAX, 0.0, 0.0); 8], next: 0 }) };
    }
    let bits = radians.to_bits();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        for &(b, sin, cos) in c.slots.iter() {
            if b == bits {
                return (sin, cos);
            }
        }
        let (sin, cos) = radians.sin_cos();
        let i = c.next;
        c.slots[i] = (bits, sin, cos);
        c.next = (i + 1) % 8;
        (sin, cos)
    })
}

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn ink_strength(ink: f32, adjustment: f32) -> f32 {
    let amount = (adjustment / 100.0).clamp(-1.0, 1.0);
    let base = ink.clamp(0.0, 1.0);
    if amount >= 0.0 {
        base + (1.0 - base) * (amount * (1.0 - base * 0.35))
    } else {
        base * (1.0 + amount)
    }
}

fn fract01(v: f32) -> f32 {
    v - v.floor()
}

/// C3 `webScreenPrintDot`: круглая точка площади `ink` в повёрнутой ячейке.
fn cmyk_dot(x: f32, y: f32, angle_degrees: f32, cell_size: f32, ink: f32) -> f32 {
    let ink = ink.clamp(0.0, 1.0);
    if ink <= 0.0 {
        return 0.0;
    }
    let (sin, cos) = sin_cos_deg(angle_degrees);
    let rotated = (x * cos - y * sin, x * sin + y * cos);
    let cell = cell_size.max(1.0);
    let cx = fract01(rotated.0 / cell) - 0.5;
    let cy = fract01(rotated.1 / cell) - 0.5;
    let radius = ink.sqrt() * 0.62;
    let distance = (cx * cx + cy * cy).sqrt();
    let edge = radius + 0.055;
    if distance <= radius {
        1.0
    } else if distance >= edge {
        0.0
    } else {
        let t = (distance - radius) / (edge - radius);
        1.0 - t * t * (3.0 - 2.0 * t)
    }
}

/// Цвет после CMYK-печати для точки `(x, y)` холста.
pub fn cmyk_pixel(rgb: [f32; 3], x: i32, y: i32, p: &CmykScreen) -> [f32; 3] {
    let cell_size = p.dot_size.clamp(2.0, 512.0);
    let pos = (x as f32 + 0.5, y as f32 + 0.5);
    let rgb = [rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0)];
    let cmy = [1.0 - rgb[0], 1.0 - rgb[1], 1.0 - rgb[2]];
    let mut k = cmy[0].min(cmy[1]).min(cmy[2]);
    let cmy_only = [
        ink_strength((cmy[0] - k) / (1.0 - k).max(1e-4), p.cyan),
        ink_strength((cmy[1] - k) / (1.0 - k).max(1e-4), p.magenta),
        ink_strength((cmy[2] - k) / (1.0 - k).max(1e-4), p.yellow),
    ];
    k = ink_strength(k.clamp(0.0, 1.0), p.black);
    let c = cmyk_dot(pos.0 - 1.0, pos.1 - 1.0, p.angle + 15.0, cell_size, cmy_only[0]);
    let m = cmyk_dot(pos.0 + 1.0, pos.1 - 1.0, p.angle + 75.0, cell_size, cmy_only[1]);
    let y_ink = cmyk_dot(pos.0 - 1.0, pos.1 + 1.0, p.angle, cell_size, cmy_only[2]);
    // C/M/Y/K — четыре отдельные печатные формы. Каждая сдвинута на один пиксель от центра
    // исходной точки, иначе при малом размере ячейки все четыре цвета ложатся почти в одну
    // точку и CMYK читается как чёрно-белая сетка, а не как цветоделение.
    let black = cmyk_dot(pos.0 + 1.0, pos.1 + 1.0, p.angle + 45.0, cell_size * 0.86, k);
    // Каждая краска гасит свой канал бумаги: C — красный, M — зелёный, Y — синий, K — все.
    // Раньше здесь было одно скалярное произведение на все три канала, из-за чего цвет
    // превращался в чёрно-белую сетку, а не в цветоделение.
    let paper = [
        (1.0 - c * 0.92) * (1.0 - black * 0.94),
        (1.0 - m * 0.90) * (1.0 - black * 0.94),
        (1.0 - y_ink * 0.86) * (1.0 - black * 0.94),
    ];
    std::array::from_fn(|i| (rgb[i] + (paper[i].clamp(0.0, 1.0) - rgb[i]) * 0.86).clamp(0.0, 1.0))
}

fn merge_at(shape: HalftoneShape) -> f32 {
    match shape {
        HalftoneShape::Round => 0.785_398_2,
        HalftoneShape::Diamond | HalftoneShape::Ellipse => 0.5,
        HalftoneShape::Square | HalftoneShape::Cross | HalftoneShape::Line => 1.0,
    }
}

fn shape_distance(shape: HalftoneShape, dx: f32, dy: f32, area: f32, period: f32) -> f32 {
    let (ax, ay) = (dx.abs(), dy.abs());
    const FRAC_1_SQRT_2: f32 = 0.707_106_78;
    match shape {
        HalftoneShape::Round => (dx * dx + dy * dy).sqrt() - period * (area / PI).sqrt(),
        HalftoneShape::Diamond => (ax + ay - period * (area * 0.5).sqrt()) * FRAC_1_SQRT_2,
        HalftoneShape::Ellipse => {
            let r = period * (area / PI).sqrt();
            let (a, b) = (r * 1.4, r * 0.7);
            (((dx * dx) / (a * a) + (dy * dy) / (b * b)).sqrt() - 1.0) * b
        }
        HalftoneShape::Square => ax.max(ay) - period * area.sqrt() * 0.5,
        HalftoneShape::Cross => ax.min(ay) - period * (1.0 - (1.0 - area).sqrt()) * 0.5,
        HalftoneShape::Line => ay - period * area * 0.5,
    }
}

fn cell_noise(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ 0x9e37_79b9;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    (h & 0xffff) as f32 / 65536.0
}

fn halftone_dot(tone: f32, x: i32, y: i32, axis: usize, p: &Halftone) -> f32 {
    let period = p.size.clamp(1.0, 512.0);
    let (sin, cos) = sin_cos_rad((p.angle + [15.0, 75.0, 0.0][axis.min(2)]).to_radians());
    let u = x as f32 * cos + y as f32 * sin;
    let v = y as f32 * cos - x as f32 * sin;
    let iu = (u / period).floor();
    let iv = (v / period).floor();
    let fu = u - iu * period;
    let fv = v - iv * period;
    let cell = (iu as i32, iv as i32);
    let jitter = p.jitter.clamp(0.0, 100.0) / 100.0;
    let ox = (cell_noise(cell.0, cell.1) - 0.5) * jitter * period;
    let oy = (cell_noise(cell.0 + 7919, cell.1 + 104_729) - 0.5) * jitter * period;
    let dx = fu - 0.5 * period - ox;
    let dy = fv - 0.5 * period - oy;
    let contrast = p.contrast.clamp(-100.0, 100.0) / 100.0;
    let brightness = p.brightness.clamp(-100.0, 100.0) / 200.0;
    let mut t = ((tone - 0.5) * (1.0 + contrast) + 0.5 + brightness).clamp(0.0, 1.0);
    let white = p.white.clamp(0.0, 100.0) / 100.0;
    let black = p.black.clamp(0.0, 100.0) / 100.0;
    if t >= 1.0 - white {
        t = 1.0;
    } else if t <= black {
        t = 0.0;
    }
    let gain = p.density.clamp(0.0, 100.0) / 50.0;
    let area = ((1.0 - t) * gain).clamp(0.0, 1.0);
    let cell_area = period * period;
    let (ax, ay) = (dx.abs(), dy.abs());
    if area <= merge_at(p.shape) {
        let sd = shape_distance(p.shape, dx, dy, area.max(1e-4), period);
        return (0.5 - sd).clamp(0.0, 1.0).min(area * cell_area);
    }
    let paper = 1.0 - area;
    let r = period * (paper / PI).sqrt();
    let (cx, cy) = (ax - 0.5 * period, ay - 0.5 * period);
    let hole = (0.5 - ((cx * cx + cy * cy).sqrt() - r)).clamp(0.0, 1.0).min(paper * cell_area);
    1.0 - hole
}

/// Цвет после растровой сетки для точки `(x, y)` холста.
pub fn halftone_pixel(rgb: [f32; 3], x: i32, y: i32, p: &Halftone) -> [f32; 3] {
    const WHITE_MIN: f32 = 252.0 / 255.0;
    if p.preserve_white && rgb.iter().all(|v| *v >= WHITE_MIN) {
        return rgb;
    }
    let c = [rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0)];
    if p.color {
        // C3's 彩色 网点 — это не три RGB-сетки, а четыре печатные формы CMYK.
        // Цветные точки C/M/Y/K сдвинуты на пиксель и ложатся как в цветовой модели:
        // C+M — синий, C+Y — зелёный, M+Y — красный, все четыре — чёрный.
        let contrast = p.contrast.clamp(-100.0, 100.0) / 100.0;
        let brightness = p.brightness.clamp(-100.0, 100.0) / 200.0;
        let tone = c.map(|v| ((v - 0.5) * (1.0 + contrast) + 0.5 + brightness).clamp(0.0, 1.0));
        let ink = (p.density.clamp(0.0, 100.0) - 50.0) * 2.0;
        let screen = CmykScreen {
            dot_size: p.size.clamp(2.0, 512.0),
            angle: p.angle,
            cyan: ink,
            magenta: ink,
            yellow: ink,
            black: ink,
        };
        cmyk_pixel(tone, x, y, &screen)
    } else {
        let tone = 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
        let v = 1.0 - halftone_dot(tone, x, y, 2, p);
        [v; 3]
    }
}

/// Горячие параметры CMYK-сетки на плитку: синусы/косинусы печатных форм и поправки
/// красок вынесены из цикла по точкам (те же выражения, что в `cmyk_pixel`).
pub(crate) struct CmykHot {
    pub(crate) cell: f32,
    pub(crate) cell_b: f32,
    pub(crate) inv_cell: f32,
    pub(crate) inv_cell_b: f32,
    pub(crate) sin: [f32; 4],
    pub(crate) cos: [f32; 4],
    pub(crate) amount: [f32; 4],
}

impl CmykHot {
    pub(crate) fn new(p: &CmykScreen) -> Self {
        let cell = p.dot_size.clamp(2.0, 512.0);
        let (s0, c0) = sin_cos_deg(p.angle + 15.0);
        let (s1, c1) = sin_cos_deg(p.angle + 75.0);
        let (s2, c2) = sin_cos_deg(p.angle);
        let (s3, c3) = sin_cos_deg(p.angle + 45.0);
        Self {
            cell,
            cell_b: cell * 0.86,
            inv_cell: 1.0 / cell,
            inv_cell_b: 1.0 / (cell * 0.86),
            sin: [s0, s1, s2, s3],
            cos: [c0, c1, c2, c3],
            amount: [
                (p.cyan / 100.0).clamp(-1.0, 1.0),
                (p.magenta / 100.0).clamp(-1.0, 1.0),
                (p.yellow / 100.0).clamp(-1.0, 1.0),
                (p.black / 100.0).clamp(-1.0, 1.0),
            ],
        }
    }
}

#[inline(always)]
fn ink_amt(ink: f32, amount: f32) -> f32 {
    let base = ink.clamp(0.0, 1.0);
    if amount >= 0.0 {
        base + (1.0 - base) * (amount * (1.0 - base * 0.35))
    } else {
        base * (1.0 + amount)
    }
}

#[inline(always)]
fn cmyk_dot_hot(x: f32, y: f32, sin: f32, cos: f32, inv_cell: f32, ink: f32) -> f32 {
    let ink = ink.clamp(0.0, 1.0);
    if ink <= 0.0 {
        return 0.0;
    }
    let rotated = (x * cos - y * sin, x * sin + y * cos);
    let cx = fract01(rotated.0 * inv_cell) - 0.5;
    let cy = fract01(rotated.1 * inv_cell) - 0.5;
    let radius = ink.sqrt() * 0.62;
    let distance = (cx * cx + cy * cy).sqrt();
    let edge = radius + 0.055;
    if distance <= radius {
        1.0
    } else if distance >= edge {
        0.0
    } else {
        let t = (distance - radius) / (edge - radius);
        1.0 - t * t * (3.0 - 2.0 * t)
    }
}

#[inline(always)]
fn cmyk_hot(rgb: [f32; 3], x: i32, y: i32, h: &CmykHot) -> [f32; 3] {
    let pos = (x as f32 + 0.5, y as f32 + 0.5);
    let rgb = [rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0)];
    let cmy = [1.0 - rgb[0], 1.0 - rgb[1], 1.0 - rgb[2]];
    let mut k = cmy[0].min(cmy[1]).min(cmy[2]);
    let denom = (1.0 - k).max(1e-4);
    let inv_denom = 1.0 / denom;
    let cmy_only = [
        ink_amt((cmy[0] - k) * inv_denom, h.amount[0]),
        ink_amt((cmy[1] - k) * inv_denom, h.amount[1]),
        ink_amt((cmy[2] - k) * inv_denom, h.amount[2]),
    ];
    k = ink_amt(k.clamp(0.0, 1.0), h.amount[3]);
    let c = cmyk_dot_hot(pos.0 - 1.0, pos.1 - 1.0, h.sin[0], h.cos[0], h.inv_cell, cmy_only[0]);
    let m = cmyk_dot_hot(pos.0 + 1.0, pos.1 - 1.0, h.sin[1], h.cos[1], h.inv_cell, cmy_only[1]);
    let y_ink = cmyk_dot_hot(pos.0 - 1.0, pos.1 + 1.0, h.sin[2], h.cos[2], h.inv_cell, cmy_only[2]);
    let black = cmyk_dot_hot(pos.0 + 1.0, pos.1 + 1.0, h.sin[3], h.cos[3], h.inv_cell_b, k);
    let paper = [
        (1.0 - c * 0.92) * (1.0 - black * 0.94),
        (1.0 - m * 0.90) * (1.0 - black * 0.94),
        (1.0 - y_ink * 0.86) * (1.0 - black * 0.94),
    ];
    std::array::from_fn(|i| (rgb[i] + (paper[i].clamp(0.0, 1.0) - rgb[i]) * 0.86).clamp(0.0, 1.0))
}

/// `(x, y)` — координаты пикселя холста для первой точки буфера (обычно `key * TILE`).
pub(crate) fn cmyk_tile_into(buf: &mut [[f32; 4]], x0: i32, y0: i32, p: &CmykScreen) {
    #[cfg(target_arch = "x86_64")]
    if crate::adjust_simd::cmyk_tile_avx2(buf, x0, y0, p) {
        return;
    }
    let hot = CmykHot::new(p);
    let inv_one = 1.0 / PX_ONE as f32;
    for (i, b) in buf.iter_mut().enumerate() {
        if b[3] <= 0.0 {
            continue;
        }
        let q = from_f32(*b);
        if q[3] == 0 {
            b[0] = 0.0;
            b[1] = 0.0;
            b[2] = 0.0;
            continue;
        }
        let a = q[3] as f32;
        let c = [q[0] as f32 / a, q[1] as f32 / a, q[2] as f32 / a];
        let x = x0 + (i % TILE as usize) as i32;
        let y = y0 + (i / TILE as usize) as i32;
        let o = cmyk_hot(c, x, y, &hot);
        let pk = |v: f32| (v.clamp(0.0, 1.0) * a + 0.5) as u16;
        b[0] = pk(o[0]) as f32 * inv_one;
        b[1] = pk(o[1]) as f32 * inv_one;
        b[2] = pk(o[2]) as f32 * inv_one;
    }
}

pub(crate) struct HalftoneHot {
    pub(crate) period: f32,
    pub(crate) inv_period: f32,
    pub(crate) contrast: f32,
    pub(crate) brightness: f32,
    pub(crate) gain: f32,
    pub(crate) white: f32,
    pub(crate) black: f32,
    pub(crate) cell_area: f32,
    pub(crate) jitter: f32,
    pub(crate) shape: HalftoneShape,
    pub(crate) merge: f32,
    pub(crate) color: bool,
    pub(crate) preserve_white: bool,
    pub(crate) sin: f32,
    pub(crate) cos: f32,
    pub(crate) cmyk: CmykHot,
}

impl HalftoneHot {
    pub(crate) fn new(p: &Halftone) -> Self {
        let period = p.size.clamp(1.0, 512.0);
        let contrast = p.contrast.clamp(-100.0, 100.0) / 100.0;
        let brightness = p.brightness.clamp(-100.0, 100.0) / 200.0;
        let white = p.white.clamp(0.0, 100.0) / 100.0;
        let black = p.black.clamp(0.0, 100.0) / 100.0;
        let gain = p.density.clamp(0.0, 100.0) / 50.0;
        let jitter = p.jitter.clamp(0.0, 100.0) / 100.0;
        // Моно-сетка всегда строит форму по оси 2 (`p.angle + 0.0`).
        let (sin, cos) = sin_cos_rad((p.angle + 0.0).to_radians());
        let ink = (p.density.clamp(0.0, 100.0) - 50.0) * 2.0;
        let cmyk = CmykHot::new(&CmykScreen {
            dot_size: p.size.clamp(2.0, 512.0),
            angle: p.angle,
            cyan: ink,
            magenta: ink,
            yellow: ink,
            black: ink,
        });
        Self {
            period,
            inv_period: 1.0 / period,
            contrast,
            brightness,
            gain,
            white,
            black,
            cell_area: period * period,
            jitter,
            shape: p.shape,
            merge: merge_at(p.shape),
            color: p.color,
            preserve_white: p.preserve_white,
            sin,
            cos,
            cmyk,
        }
    }
}

#[inline(always)]
fn halftone_dot_hot(tone: f32, x: i32, y: i32, h: &HalftoneHot) -> f32 {
    let period = h.period;
    let u = x as f32 * h.cos + y as f32 * h.sin;
    let v = y as f32 * h.cos - x as f32 * h.sin;
    let iu = (u * h.inv_period).floor();
    let iv = (v * h.inv_period).floor();
    let fu = u - iu * period;
    let fv = v - iv * period;
    let (ox, oy) = if h.jitter > 0.0 {
        let cell = (iu as i32, iv as i32);
        (
            (cell_noise(cell.0, cell.1) - 0.5) * h.jitter * period,
            (cell_noise(cell.0 + 7919, cell.1 + 104_729) - 0.5) * h.jitter * period,
        )
    } else {
        (0.0, 0.0)
    };
    let dx = fu - 0.5 * period - ox;
    let dy = fv - 0.5 * period - oy;
    let mut t = ((tone - 0.5) * (1.0 + h.contrast) + 0.5 + h.brightness).clamp(0.0, 1.0);
    if t >= 1.0 - h.white {
        t = 1.0;
    } else if t <= h.black {
        t = 0.0;
    }
    let area = ((1.0 - t) * h.gain).clamp(0.0, 1.0);
    let (ax, ay) = (dx.abs(), dy.abs());
    if area <= h.merge {
        let sd = shape_distance(h.shape, dx, dy, area.max(1e-4), period);
        return (0.5 - sd).clamp(0.0, 1.0).min(area * h.cell_area);
    }
    let paper = 1.0 - area;
    let r = period * (paper / PI).sqrt();
    let (cx, cy) = (ax - 0.5 * period, ay - 0.5 * period);
    let hole = (0.5 - ((cx * cx + cy * cy).sqrt() - r)).clamp(0.0, 1.0).min(paper * h.cell_area);
    1.0 - hole
}

pub(crate) fn halftone_tile_into(buf: &mut [[f32; 4]], x0: i32, y0: i32, p: &Halftone) {
    #[cfg(target_arch = "x86_64")]
    if crate::adjust_simd::halftone_tile_avx2(buf, x0, y0, p) {
        return;
    }
    const WHITE_MIN: f32 = 252.0 / 255.0;
    let hot = HalftoneHot::new(p);
    let inv_one = 1.0 / PX_ONE as f32;
    for (i, b) in buf.iter_mut().enumerate() {
        if b[3] <= 0.0 {
            continue;
        }
        let q = from_f32(*b);
        if q[3] == 0 {
            b[0] = 0.0;
            b[1] = 0.0;
            b[2] = 0.0;
            continue;
        }
        let a = q[3] as f32;
        let c = [q[0] as f32 / a, q[1] as f32 / a, q[2] as f32 / a];
        let x = x0 + (i % TILE as usize) as i32;
        let y = y0 + (i / TILE as usize) as i32;
        let o = if hot.preserve_white && c.iter().all(|v| *v >= WHITE_MIN) {
            c
        } else if hot.color {
            let tone = c.map(|v| ((v.clamp(0.0, 1.0) - 0.5) * (1.0 + hot.contrast) + 0.5 + hot.brightness).clamp(0.0, 1.0));
            // `cmyk_pixel` сам заново ограничивает вход — как в общем пути.
            let cc = [tone[0].clamp(0.0, 1.0), tone[1].clamp(0.0, 1.0), tone[2].clamp(0.0, 1.0)];
            cmyk_hot(cc, x, y, &hot.cmyk)
        } else {
            let cl = [c[0].clamp(0.0, 1.0), c[1].clamp(0.0, 1.0), c[2].clamp(0.0, 1.0)];
            let tone = 0.3 * cl[0] + 0.59 * cl[1] + 0.11 * cl[2];
            let v = 1.0 - halftone_dot_hot(tone, x, y, &hot);
            [v; 3]
        };
        let pk = |v: f32| (v.clamp(0.0, 1.0) * a + 0.5) as u16;
        b[0] = pk(o[0]) as f32 * inv_one;
        b[1] = pk(o[1]) as f32 * inv_one;
        b[2] = pk(o[2]) as f32 * inv_one;
    }
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn smoothstep(edge0: f32, edge1: f32, value: f32) -> f32 {
    if edge0 >= edge1 {
        return if value < edge0 { 0.0 } else { 1.0 };
    }
    let t = clamp01((value - edge0) / (edge1 - edge0));
    t * t * (3.0 - 2.0 * t)
}

fn sample_weight(distance: f32, thickness: f32) -> f32 {
    let reach = thickness.max(0.1);
    let soft_edge = 1.35f32.max(reach * 0.42);
    let radial = 1.0 - smoothstep(reach, reach + soft_edge, distance);
    let center_fade = smoothstep(0.12, 0.45f32.max(reach * 0.28), distance);
    clamp01(radial * center_fade)
}

fn line_radius(thickness: f32) -> i32 {
    let t = thickness.max(0.1);
    let soft = 1.35f32.max(t * 0.42);
    (t + soft).ceil().min(10.0) as i32
}

fn ring(thickness: f32) -> (Vec<(i32, i32, f32)>, f32, i32) {
    let t = thickness.max(0.1);
    let soft = 1.35f32.max(t * 0.42);
    let outer = t + soft;
    let outer_sq = outer * outer;
    let radius = line_radius(t);
    let mut offsets = Vec::new();
    let mut sum = 0.0;
    for oy in -radius..=radius {
        for ox in -radius..=radius {
            if ox == 0 && oy == 0 {
                continue;
            }
            let d2 = (ox * ox + oy * oy) as f32;
            if d2 >= outer_sq {
                continue;
            }
            let w = sample_weight(d2.sqrt(), t);
            if w > 0.0 {
                offsets.push((ox, oy, w));
                sum += w;
            }
        }
    }
    (offsets, sum.max(1e-5), radius)
}

fn tap_value(center_luma: f32, center: [f32; 3], neighbor_luma: f32, neighbor: &[f32; 4], weight: f32) -> f32 {
    let luma_term = (neighbor_luma - center_luma).abs() * 2.4;
    if luma_term >= 1.0 {
        return weight;
    }
    let d = [neighbor[0] - center[0], neighbor[1] - center[1], neighbor[2] - center[2]];
    let chroma_sq = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    if chroma_sq * 2.1025 <= luma_term * luma_term * 0.9999 {
        return luma_term * weight;
    }
    (chroma_sq.sqrt() * 1.45).max(luma_term).min(1.0) * weight
}

/// Смещения кольца и сумма весов для видеокарты: то же поле, что [`line_art_field`],
/// но ядро считается шейдером (там нужен список смещений).
pub fn line_art_taps(thickness: f32) -> (Vec<[f32; 4]>, f32) {
    let (offsets, sum, _radius) = ring(thickness);
    (offsets.into_iter().map(|(dx, dy, w)| [dx as f32, dy as f32, w, 0.0]).collect(), sum)
}

/// Скалярный расчёт поля для точек вне прямоугольника `(x_lo..x_hi, y_lo..y_hi)`
/// (внутри прямоугольника его считает векторный проход). Формулы — прежние.
#[allow(clippy::too_many_arguments)]
fn line_art_field_scalar(
    padded: &[[f32; 4]],
    luma_all: &[f32],
    pw: usize,
    ph: usize,
    ox: usize,
    oy: usize,
    w: usize,
    h: usize,
    offsets: &[(i32, i32, f32)],
    weight_sum: f32,
    skip: (usize, usize, usize, usize),
    out: &mut [f32],
) {
    let (sx0, sx1, sy0, sy1) = skip;
    for y in 0..h {
        let py = oy + y;
        for x in 0..w {
            if y >= sy0 && y < sy1 && x >= sx0 && x < sx1 {
                continue;
            }
            let px = ox + x;
            let i = py * pw + px;
            if padded[i][3] <= 0.0 {
                continue;
            }
            let c = [padded[i][0], padded[i][1], padded[i][2]];
            let center_luma = luma_all[i];
            let mut acc = 0.0;
            for &(dx, dy, weight) in offsets {
                let nx = px as i32 + dx;
                let ny = py as i32 + dy;
                if nx < 0 || ny < 0 || nx >= pw as i32 || ny >= ph as i32 {
                    continue;
                }
                let ni = ny as usize * pw + nx as usize;
                // nx, ny уже проверены по границам `padded`
                let neighbor = unsafe { padded.get_unchecked(ni) };
                acc += tap_value(center_luma, c, unsafe { *luma_all.get_unchecked(ni) }, neighbor, weight);
            }
            out[y * w + x] = clamp01(acc / weight_sum);
        }
    }
}

/// Векторный (AVX2) расчёт внутреннего прямоугольника: 8 точек за шаг, порядок слагаемых
/// по кольцу тот же, что в скалярном проходе, поэтому поле совпадает побитово.
#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn line_art_field_avx2(
    padded: &[[f32; 4]],
    luma_all: &[f32],
    pw: usize,
    ph: usize,
    ox: usize,
    oy: usize,
    w: usize,
    h: usize,
    offsets: &[(i32, i32, f32)],
    weight_sum: f32,
    rect: (usize, usize, usize, usize),
    out: &mut [f32],
) {
    use std::arch::x86_64::*;
    let (x0, x1, y0, y1) = rect;
    let n = padded.len();
    let mut pr = Vec::with_capacity(n);
    let mut pg = Vec::with_capacity(n);
    let mut pb = Vec::with_capacity(n);
    let mut pl = Vec::with_capacity(n);
    let mut pm = Vec::with_capacity(n);
    for (i, p) in padded.iter().enumerate() {
        pr.push(p[0]);
        pg.push(p[1]);
        pb.push(p[2]);
        pl.push(luma_all[i]);
        pm.push(if p[3] > 0.0 { u32::MAX } else { 0 });
    }
    let sign_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7fff_ffff));
    let c24 = _mm256_set1_ps(2.4);
    let c21025 = _mm256_set1_ps(2.1025);
    let c09999 = _mm256_set1_ps(0.9999);
    let c145 = _mm256_set1_ps(1.45);
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let wsum = _mm256_set1_ps(weight_sum);
    // Смещение соседа в плоском массиве не зависит от точки — считаем один раз.
    let idx_offsets: Vec<(isize, f32)> = offsets
        .iter()
        .map(|&(dx, dy, weight)| (dy as isize * pw as isize + dx as isize, weight))
        .collect();
    for y in y0..y1 {
        let py = oy + y;
        let mut x = x0;
        while x + 8 <= x1 {
            let px = ox + x;
            let ci = py * pw + px;
            let cr = _mm256_loadu_ps(pr.as_ptr().add(ci));
            let cg = _mm256_loadu_ps(pg.as_ptr().add(ci));
            let cb = _mm256_loadu_ps(pb.as_ptr().add(ci));
            let cl = _mm256_loadu_ps(pl.as_ptr().add(ci));
            let mut acc = zero;
            for &(off, weight) in &idx_offsets {
                let ni = (ci as isize + off) as usize;
                let nl = _mm256_loadu_ps(pl.as_ptr().add(ni));
                let nr = _mm256_loadu_ps(pr.as_ptr().add(ni));
                let ng = _mm256_loadu_ps(pg.as_ptr().add(ni));
                let nb = _mm256_loadu_ps(pb.as_ptr().add(ni));
                let diff = _mm256_and_ps(_mm256_sub_ps(nl, cl), sign_mask);
                let lt = _mm256_mul_ps(diff, c24);
                let cond_luma = _mm256_cmp_ps(lt, one, _CMP_GE_OQ);
                let d0 = _mm256_sub_ps(nr, cr);
                let d1 = _mm256_sub_ps(ng, cg);
                let d2 = _mm256_sub_ps(nb, cb);
                let dsq = _mm256_add_ps(
                    _mm256_add_ps(_mm256_mul_ps(d0, d0), _mm256_mul_ps(d1, d1)),
                    _mm256_mul_ps(d2, d2),
                );
                let lhs = _mm256_mul_ps(dsq, c21025);
                let rhs = _mm256_mul_ps(_mm256_mul_ps(lt, lt), c09999);
                let cond_c = _mm256_cmp_ps(lhs, rhs, _CMP_LE_OQ);
                let sm = _mm256_mul_ps(_mm256_sqrt_ps(dsq), c145);
                let cval = _mm256_min_ps(_mm256_max_ps(sm, lt), one);
                let base = _mm256_blendv_ps(cval, lt, cond_c);
                let val = _mm256_blendv_ps(base, one, cond_luma);
                let wv = _mm256_mul_ps(val, _mm256_set1_ps(weight));
                acc = _mm256_add_ps(acc, wv);
            }
            let q = _mm256_div_ps(acc, wsum);
            let clamped = _mm256_min_ps(_mm256_max_ps(q, zero), one);
            let mask = _mm256_castsi256_ps(_mm256_loadu_si256(pm.as_ptr().add(ci) as *const __m256i));
            let res = _mm256_blendv_ps(zero, clamped, mask);
            _mm256_storeu_ps(out.as_mut_ptr().add(y * w + x), res);
            x += 8;
        }
    }
}

/// Поле `maxDiff` для **центральной** плитки `w×h`, лежащей в `padded` с отступом
/// `(ox, oy)`. В `padded` должны быть соседи не меньше чем на [`line_radius`] пикселей,
/// иначе край плитки снова даст шов.
#[allow(clippy::too_many_arguments)]
pub fn line_art_field(padded: &[[f32; 4]], pw: usize, ph: usize, ox: usize, oy: usize, w: usize, h: usize, thickness: f32) -> Vec<f32> {
    let (offsets, weight_sum, _radius) = ring(thickness);
    let luma_all: Vec<f32> = padded.iter().map(|p| luma([p[0], p[1], p[2]])).collect();
    let mut out = vec![0.0f32; w * h];
    if offsets.is_empty() || w == 0 || h == 0 {
        return out;
    }
    // Прямоугольник, в котором все соседи по кольцу заведомо внутри `padded`.
    let (mut min_dx, mut max_dx, mut min_dy, mut max_dy) = (0i32, 0i32, 0i32, 0i32);
    for &(dx, dy, _) in &offsets {
        min_dx = min_dx.min(dx);
        max_dx = max_dx.max(dx);
        min_dy = min_dy.min(dy);
        max_dy = max_dy.max(dy);
    }
    let x_lo = (-(ox as i32 + min_dx)).max(0).min(w as i32) as usize;
    let x_hi = (pw as i32 - 1 - ox as i32 - max_dx + 1).max(0).min(w as i32) as usize;
    let y_lo = (-(oy as i32 + min_dy)).max(0).min(h as i32) as usize;
    let y_hi = (ph as i32 - 1 - oy as i32 - max_dy + 1).max(0).min(h as i32) as usize;
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx2") && x_hi > x_lo && y_hi > y_lo {
            let x_vec_end = x_lo + ((x_hi - x_lo) / 8) * 8;
            if x_vec_end > x_lo {
                unsafe {
                    line_art_field_avx2(
                        padded,
                        &luma_all,
                        pw,
                        ph,
                        ox,
                        oy,
                        w,
                        h,
                        &offsets,
                        weight_sum,
                        (x_lo, x_vec_end, y_lo, y_hi),
                        &mut out,
                    );
                }
                line_art_field_scalar(
                    padded,
                    &luma_all,
                    pw,
                    ph,
                    ox,
                    oy,
                    w,
                    h,
                    &offsets,
                    weight_sum,
                    (x_lo, x_vec_end, y_lo, y_hi),
                    &mut out,
                );
                return out;
            }
        }
    }
    line_art_field_scalar(padded, &luma_all, pw, ph, ox, oy, w, h, &offsets, weight_sum, (0, 0, 0, 0), &mut out);
    out
}

/// Наложить чернила «线条强化» на premultiplied-буфер `buf` (центральная плитка).
pub fn line_art_apply(buf: &mut [[f32; 4]], field: &[f32], p: &LineArt) {
    if crate::adjust_simd::line_art_apply_avx2(buf, field, p) {
        return;
    }
    line_art_apply_scalar(buf, field, p);
}

fn line_art_apply_scalar(buf: &mut [[f32; 4]], field: &[f32], p: &LineArt) {
    let intensity = p.intensity.clamp(0.0, 300.0) / 100.0;
    if intensity <= 1e-6 {
        return;
    }
    let sharpness = p.sharpness.clamp(0.0, 100.0) / 100.0;
    let zone = [
        clamp01(p.shadows / 100.0),
        clamp01(p.midtones / 100.0),
        clamp01(p.highlights / 100.0),
    ];
    let line_color = [p.color[0] as f32 / 255.0, p.color[1] as f32 / 255.0, p.color[2] as f32 / 255.0];
    let edge_soft = (0.085 - sharpness.powf(1.35) * 0.082).max(1e-5);
    for (i, px) in buf.iter_mut().enumerate() {
        let a = px[3];
        if a <= 0.0 {
            continue;
        }
        let c = [px[0] / a, px[1] / a, px[2] / a];
        let t = luma(c).clamp(0.0, 1.0);
        let w = [
            clamp01((0.5 - t) * 2.0),
            clamp01(1.0 - (t - 0.5).abs() * 2.0),
            clamp01((t - 0.5) * 2.0),
        ];
        let opacity = clamp01(w[0] * zone[0] + w[1] * zone[1] + w[2] * zone[2]);
        if opacity <= 1e-6 {
            continue;
        }
        let max_diff = field.get(i).copied().unwrap_or(0.0);
        let edge_mask = smoothstep(0.06, 0.06 + edge_soft, max_diff);
        let alpha = clamp01(edge_mask * (max_diff * 1.2).clamp(0.0, 1.0) * intensity * opacity);
        if alpha <= 0.0 {
            continue;
        }
        let blended = match p.blend {
            LineArtBlend::Normal => line_color,
            LineArtBlend::Multiply => [c[0] * line_color[0], c[1] * line_color[1], c[2] * line_color[2]],
            LineArtBlend::Screen => [
                1.0 - (1.0 - c[0]) * (1.0 - line_color[0]),
                1.0 - (1.0 - c[1]) * (1.0 - line_color[1]),
                1.0 - (1.0 - c[2]) * (1.0 - line_color[2]),
            ],
            LineArtBlend::Overlay => std::array::from_fn(|ch| {
                if c[ch] >= 0.5 {
                    1.0 - 2.0 * (1.0 - c[ch]) * (1.0 - line_color[ch])
                } else {
                    2.0 * c[ch] * line_color[ch]
                }
            }),
        };
        for ch in 0..3 {
            px[ch] = clamp01(c[ch] + (blended[ch] - c[ch]) * alpha) * a;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmyk_keeps_the_ink_colors() {
        // Голубой исходник: C гасит красный канал, M и Y почти не должны его трогать.
        // Раньше все каналы гасились одним и тем же произведением красок и цвет
        // сваливался в серую сетку.
        let p = CmykScreen { dot_size: 16.0, angle: 0.0, cyan: 0.0, magenta: 0.0, yellow: 0.0, black: 0.0 };
        let mut max_spread = 0.0f32;
        for y in 0..48 {
            for x in 0..48 {
                let out = cmyk_pixel([0.2, 0.8, 0.9], x, y, &p);
                let spread = out.iter().cloned().fold(0.0f32, f32::max) - out.iter().cloned().fold(1.0f32, f32::min);
                max_spread = max_spread.max(spread);
            }
        }
        assert!(max_spread > 0.3, "CMYK потерял цвет: максимальный разброс каналов {max_spread}");
    }

    #[test]
    fn halftone_color_mode_prints_cmyk() {
        let p = Halftone { size: 64.0, angle: 0.0, color: true, ..Default::default() };
        let mut max_spread = 0.0f32;
        for y in 0..64 {
            for x in 0..64 {
                let out = halftone_pixel([0.2, 0.8, 0.9], x, y, &p);
                let max = out.iter().cloned().fold(0.0f32, f32::max);
                let min = out.iter().cloned().fold(1.0f32, f32::min);
                max_spread = max_spread.max(max - min);
            }
        }
        assert!(max_spread > 0.3, "彩色网点 должен печатать CMYK, а не серую сетку: {max_spread}");
    }

    #[test]
    fn cmyk_and_halftone_change_the_tone() {
        let c = cmyk_pixel([0.5, 0.5, 0.5], 3, 4, &CmykScreen::default());
        assert!(c.iter().any(|v| (*v - 0.5).abs() > 0.01));
        let h = halftone_pixel([0.5, 0.5, 0.5], 3, 4, &Halftone::default());
        assert!(h.iter().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    #[ignore = "замер"]
    fn field_lanes_probe() {
        let n = 84usize;
        let mut px = vec![[0.0f32; 4]; n * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                px[y * n + x] = [v, 1.0 - v, v * 0.5, 1.0];
            }
        }
        let la = LineArt::default();
        let (offsets, weight_sum, _radius) = ring(la.thickness);
        let luma_all: Vec<f32> = px.iter().map(|p| luma([p[0], p[1], p[2]])).collect();
        let lanes = 12;
        for pass in 0..4 {
            let t = std::time::Instant::now();
            let mut out = vec![0.0f32; 64 * 64];
            let chunk = (64usize).div_ceil(lanes);
            std::thread::scope(|s| {
                for (i, rows) in out.chunks_mut(chunk * 64).enumerate() {
                    let offsets = &offsets;
                    let luma_all = &luma_all;
                    let padded = &px;
                    s.spawn(move || {
                        for (y, row) in rows.chunks_mut(64).enumerate() {
                            let py = 10 + i * chunk + y;
                            for x in 0..64 {
                                let px_i = 10 + x;
                                let i2 = py * n + px_i;
                                if padded[i2][3] <= 0.0 {
                                    continue;
                                }
                                let c = [padded[i2][0], padded[i2][1], padded[i2][2]];
                                let center_luma = luma_all[i2];
                                let mut acc = 0.0;
                                for &(dx, dy, weight) in offsets {
                                    let nx = px_i as i32 + dx;
                                    let ny = py as i32 + dy;
                                    if nx < 0 || ny < 0 || nx >= n as i32 || ny >= n as i32 {
                                        continue;
                                    }
                                    let ni = ny as usize * n + nx as usize;
                                    acc += tap_value(center_luma, c, luma_all[ni], &padded[ni], weight);
                                }
                                row[x] = clamp01(acc / weight_sum);
                            }
                        }
                    });
                }
            });
            eprintln!("lanes {lanes} pass {pass}: {:?}", t.elapsed());
        }
    }

    #[test]
    #[ignore = "замер"]
    fn field_offset_major_probe() {
        let n = 84usize;
        let mut px = vec![[0.0f32; 4]; n * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                px[y * n + x] = [v, 1.0 - v, v * 0.5, 1.0];
            }
        }
        let la = LineArt::default();
        let (offsets, weight_sum, _) = ring(la.thickness);
        eprintln!("смещений: {}", offsets.len());
        let luma_all: Vec<f32> = px.iter().map(|p| luma([p[0], p[1], p[2]])).collect();
        for pass in 0..3 {
            let t = std::time::Instant::now();
            let mut out = vec![0.0f32; 64 * 64];
            for &(dx, dy, weight) in &offsets {
                for y in 0..64usize {
                    let py = 10 + y;
                    for x in 0..64usize {
                        let pxx = 10 + x;
                        let i = py * n + pxx;
                        if px[i][3] <= 0.0 {
                            continue;
                        }
                        let nx = (pxx as i32 + dx) as usize;
                        let ny = (py as i32 + dy) as usize;
                        let ni = ny * n + nx;
                        out[y * 64 + x] += tap_value(luma_all[i], [px[i][0], px[i][1], px[i][2]], luma_all[ni], &px[ni], weight);
                    }
                }
            }
            for v in out.iter_mut() {
                *v = clamp01(*v / weight_sum);
            }
            eprintln!("offset-major проход {pass}: {:?}", t.elapsed());
        }
    }

    #[test]
    #[ignore = "замер"]
    fn field_speed_probe() {
        let n = 84usize;
        let mut px = vec![[0.0f32; 4]; n * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                px[y * n + x] = [v, 1.0 - v, v * 0.5, 1.0];
            }
        }
        let la = LineArt::default();
        for pass in 0..3 {
            let t = std::time::Instant::now();
            let field = line_art_field(&px, n, n, 10, 10, 64, 64, la.thickness);
            let e1 = t.elapsed();
            let mut adj = px.clone();
            let t2 = std::time::Instant::now();
            line_art_apply(&mut adj, &field, &la);
            eprintln!("pass {pass}: поле {e1:?}, наложение {:?}", t2.elapsed());
        }
    }

    #[test]
    fn avx2_field_matches_scalar_bits() {
        #[cfg(target_arch = "x86_64")]
        {
            if !is_x86_feature_detected!("avx2") {
                return;
            }
            for (n, pad) in [(84usize, 10usize), (72, 4), (66, 1)] {
                let mut px = vec![[0.0f32; 4]; n * n];
                for y in 0..n {
                    for x in 0..n {
                        let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                        let a = if (x / 9 + y / 11) % 5 == 0 { 0.0 } else { if (x + y) % 3 == 0 { 0.5 } else { 1.0 } };
                        px[y * n + x] = [v * a, (1.0 - v) * a, v * 0.5 * a, a];
                    }
                }
                for thickness in [3.0f32, 13.0, 24.0] {
                    let (offsets, weight_sum, _) = ring(thickness);
                    let luma_all: Vec<f32> = px.iter().map(|p| luma([p[0], p[1], p[2]])).collect();
                    let mut scalar = vec![0.0f32; 64 * 64];
                    line_art_field_scalar(&px, &luma_all, n, n, pad, pad, 64, 64, &offsets, weight_sum, (0, 0, 0, 0), &mut scalar);
                    let fast = line_art_field(&px, n, n, pad, pad, 64, 64, thickness);
                    let worst = scalar.iter().zip(&fast).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                    assert_eq!(worst, 0.0, "n={n} pad={pad} толщина {thickness}: разница {worst}");
                }
            }
        }
    }

    #[test]
    fn line_art_leaves_flat_areas_and_inks_an_edge() {
        let mut px = vec![[1.0, 1.0, 1.0, 1.0]; 64 * 64];
        for y in 0..64 {
            for x in 32..64 {
                px[y * 64 + x] = [0.05, 0.05, 0.05, 1.0];
            }
        }
        let field = line_art_field(&px, 64, 64, 0, 0, 64, 64, 13.0);
        let mut out = px.clone();
        line_art_apply(&mut out, &field, &LineArt::default());
        assert!(out[32 * 64 + 31][0] < 0.9);
        assert!((out[0][0] - 1.0).abs() < 1e-6);
    }

    /// AVX2-наложение «линий» совпадает со скалярным бит в бит (все режимы, зоны, альфы).
    #[test]
    fn avx2_line_art_apply_matches_scalar_bits() {
        #[cfg(target_arch = "x86_64")]
        {
            if !is_x86_feature_detected!("avx2") {
                return;
            }
            let n = 64usize;
            let mut px = vec![[0.0f32; 4]; n * n];
            for y in 0..n {
                for x in 0..n {
                    let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                    let a = if (x / 9 + y / 11) % 5 == 0 {
                        0.0
                    } else if (x + y) % 3 == 0 {
                        0.5
                    } else {
                        1.0
                    };
                    px[y * n + x] = [v * a, (1.0 - v) * a, v * 0.5 * a, a];
                }
            }
            let field: Vec<f32> = (0..n * n).map(|i| (((i * 37) % 100) as f32 / 100.0) * 0.25).collect();
            for blend in [LineArtBlend::Normal, LineArtBlend::Multiply, LineArtBlend::Screen, LineArtBlend::Overlay] {
                for (intensity, sharpness, shadows, midtones, highlights) in
                    [(100.0f32, 50.0f32, 70.0f32, 100.0f32, 50.0f32), (260.0, 0.0, 100.0, 0.0, 100.0), (33.0, 100.0, -5.0, 60.0, 250.0)]
                {
                    let la = LineArt { intensity, sharpness, shadows, midtones, highlights, blend, ..Default::default() };
                    let mut a = px.clone();
                    let mut b = px.clone();
                    line_art_apply_scalar(&mut a, &field, &la);
                    let used = crate::adjust_simd::line_art_apply_avx2(&mut b, &field, &la);
                    assert!(used, "AVX2-путь должен был включиться");
                    let differ = a.iter().zip(&b).filter(|(p, q)| p.iter().zip(q.iter()).any(|(x, y)| x.to_bits() != y.to_bits())).count();
                    assert_eq!(differ, 0, "режим {blend:?} интенсивность {intensity}: {differ} точек разошлись");
                }
            }
        }
    }

    /// AVX2-перевод плитки в RGBA8 для показа совпадает со скалярным бит в бит.
    #[test]
    fn avx2_rgba8_from_f32_matches_scalar_bits() {
        #[cfg(target_arch = "x86_64")]
        {
            if !is_x86_feature_detected!("avx2") {
                return;
            }
            let mut buf = vec![[0.0f32; 4]; 4096 + 5];
            let mut s = 0x1234_5678_9abc_def0u64;
            for (i, px) in buf.iter_mut().enumerate() {
                let mut last = 0.0f32;
                for c in 0..4 {
                    s ^= s << 13;
                    s ^= s >> 7;
                    s ^= s << 17;
                    let v = (s >> 11) as f32 / (1u64 << 53) as f32;
                    last = v;
                    px[c] = match (i * 3 + c) % 23 {
                        0 => 0.0,
                        2 => (v - 0.5) * 2.0, // выход за [0, 1]
                        _ => v,
                    };
                }
                // большинство точек непрозрачны (быстрый AVX2-путь), часть — с хитрой альфой
                px[3] = match i % 9 {
                    0 => 0.0,
                    1 => 0.5 * last,
                    2 => 1.0 + last, // > 1 → clamp к 1, непрозрачный путь
                    3 => f32::NAN,
                    _ => 1.0,
                };
                if i % 41 == 0 {
                    px[1] = f32::NAN;
                    px[3] = 1.0;
                }
            }
            let mut a = vec![0u8; buf.len() * 4];
            let mut b = vec![0u8; buf.len() * 4];
            let used = crate::adjust_simd::rgba8_from_f32_tile(&buf, &mut a);
            assert!(used, "AVX2-путь должен был включиться");
            for (i, px) in buf.iter().enumerate() {
                let c = crate::pixel::to_rgba8(crate::pixel::from_f32(*px));
                b[i * 4..i * 4 + 4].copy_from_slice(&c);
            }
            assert!(a == b, "RGBA8 AVX2 разошёлся со скалярным");
        }
    }

    /// AVX2-наложение обычного слоя совпадает со скалярным циклом бит в бит.
    #[test]
    fn avx2_blend_normal_matches_scalar_bits() {
        #[cfg(target_arch = "x86_64")]
        {
            if !is_x86_feature_detected!("avx2") {
                return;
            }
            let n = 64usize;
            let mut s = 0x9e37_79b9_7f4a_7c15u64;
            let mut rnd = move || {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s
            };
            let mut src: Vec<crate::pixel::Px> = (0..n).map(|_| {
                let r = rnd();
                let mut p = [0u16; 4];
                for c in 0..4 {
                    p[c] = ((r >> (c * 16)) & 0x7fff) as u16;
                }
                if r % 5 == 0 {
                    p[3] = 0;
                }
                if r % 7 == 0 {
                    p[3] = 0x7fff;
                }
                p
            }).collect();
            src[3] = [0, 0, 0, 0];
            src[4] = [0x7fff, 0x7fff, 0x7fff, 0x7fff];
            let dst0: Vec<[f32; 4]> = (0..n).map(|i| {
                let r = rnd();
                let mut d = [0.0f32; 4];
                for c in 0..4 {
                    d[c] = ((r >> (c * 16)) & 0xffff) as f32 / 65536.0 - 0.25;
                }
                if i % 11 == 0 {
                    d[0] = -0.0;
                    d[3] = 0.0;
                }
                d
            }).collect();
            for op in [1.0f32, 0.5, 0.37, 0.01] {
                let mut a = dst0.clone();
                let mut b = dst0.clone();
                for (dst, p) in a.iter_mut().zip(src.iter()) {
                    if p[3] == 0 {
                        continue;
                    }
                    let s = crate::pixel::to_f32(*p);
                    let sa = s[3] * op;
                    let inv = 1.0 - sa;
                    *dst = [s[0] * op + dst[0] * inv, s[1] * op + dst[1] * inv, s[2] * op + dst[2] * inv, sa + dst[3] * inv];
                }
                let used = crate::adjust_simd::blend_normal_tile_avx2(&mut b, &src, op);
                assert!(used, "AVX2-путь должен был включиться");
                for i in 0..n {
                    for c in 0..4 {
                        assert_eq!(a[i][c].to_bits(), b[i][c].to_bits(), "op={op} i={i} c={c}: {} vs {}", a[i][c], b[i][c]);
                    }
                }
            }
        }
    }

    /// Пачка обычных слоёв одним проходом (`blend_normal_stack_avx2`) должна совпадать
    /// бит в бит с последовательным наложением тех же слоёв.
    #[test]
    fn blend_normal_stack_avx2_bit_exact() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let n = 64usize;
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut dst0 = vec![[0.0f32; 4]; n];
        for (i, d) in dst0.iter_mut().enumerate() {
            for c in 0..4 {
                d[c] = ((rnd() >> (c * 16)) & 0xffff) as f32 / 65536.0 - 0.25;
            }
            if i % 13 == 0 {
                d[3] = 1.0;
            }
        }
        let layers: Vec<(Vec<crate::pixel::Px>, f32)> = (0..6)
            .map(|l| {
                let mut t = vec![[0u16; 4]; n];
                for (i, px) in t.iter_mut().enumerate() {
                    let a = if (i + l * 3) % 5 == 0 { 0u16 } else { (rnd() % 0xffff) as u16 };
                    px[0] = ((rnd() % 0x10000) as u16).min(a);
                    px[1] = ((rnd() % 0x10000) as u16).min(a);
                    px[2] = ((rnd() % 0x10000) as u16).min(a);
                    px[3] = a;
                }
                t[4] = [0x7fff, 0x7fff, 0x7fff, 0x7fff];
                (t, [1.0f32, 0.5, 0.37, 0.01, 0.83, 1.0][l])
            })
            .collect();
        let mut a = dst0.clone();
        for (t, op) in &layers {
            for (dst, p) in a.iter_mut().zip(t.iter()) {
                if p[3] == 0 {
                    continue;
                }
                let s = crate::pixel::to_f32(*p);
                let sa = s[3] * op;
                let inv = 1.0 - sa;
                *dst = [s[0] * op + dst[0] * inv, s[1] * op + dst[1] * inv, s[2] * op + dst[2] * inv, sa + dst[3] * inv];
            }
        }
        let mut b = dst0.clone();
        let refs: Vec<(&[crate::pixel::Px], f32)> = layers.iter().map(|(t, op)| (t.as_slice(), *op)).collect();
        let used = crate::adjust_simd::blend_normal_stack_avx2(&mut b, &refs);
        assert!(used, "AVX2-путь должен был включиться");
        for i in 0..n {
            for c in 0..4 {
                assert_eq!(a[i][c].to_bits(), b[i][c].to_bits(), "i={i} c={c}: {} vs {}", a[i][c], b[i][c]);
            }
        }
    }

    #[test]
    fn details_emboss_lights_slopes_and_preserves_colour() {
        let n = TILE as usize * TILE as usize;
        let base = vec![[0.45f32 * 0.8, 0.35, 0.25, 0.8]; n];
        let mut field = vec![[0.0f32; 4]; n];
        field[0][3] = 0.5;
        field[1][3] = -0.5;
        let mut pos = vec![[0.0f32; 4]; n];
        let mut neg = vec![[0.0f32; 4]; n];
        let dp = crate::adjust::Details {
            sharpness: 0.0,
            clarity: 0.0,
            dehaze: 0.0,
            structure: 0.0,
            center: 0.0,
            emboss: 100.0,
        };
        let dn = crate::adjust::Details { emboss: -100.0, ..dp };
        details_combine_tile(&mut pos, &base, &field, (0, 0), (64, 64), &dp);
        details_combine_tile(&mut neg, &base, &field, (0, 0), (64, 64), &dn);
        let luma = |p: [f32; 4]| (p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722) / p[3];
        for i in [0usize, 1, 2] {
            assert_eq!(pos[i][3], 0.8, "alpha preserved");
            assert!(luma(pos[i]).is_finite() && luma(neg[i]).is_finite());
        }
        assert!(luma(pos[0]) > luma(neg[0]), "positive emboss lights and reverse shades");
        assert!(luma(pos[0]) > luma(base[0]) + 0.02, "positive lighting lifts");
        assert!(luma(pos[1]) < luma(base[1]) - 0.02, "negative lighting shades");
        assert!((luma(pos[2]) - luma(base[2])).abs() < 1e-6 && (pos[2][3] - base[2][3]).abs() < 1e-6, "flat field is identity");
        let ratio = |p: [f32; 4]| [p[1] / p[0], p[2] / p[0]];
        let (r0, r1) = (ratio(base[0]), ratio(pos[0]));
        assert!((r0[0] - r1[0]).abs() < 1e-6 && (r0[1] - r1[1]).abs() < 1e-6, "hue kept");
        assert_eq!(emboss_lighting(0.5, 0.5, 0.5, 0.5), 0.0);
        let lit = emboss_lighting(0.5, 0.5, 0.4, 0.6);
        let shaded = emboss_lighting(0.5, 0.5, 0.6, 0.4);
        assert!(lit > 0.0 && shaded < 0.0, "slope facing the top light is lit, opposite shaded");
    }

    #[test]
    fn details_combine_sse_matches_scalar() {
        let n = TILE as usize * TILE as usize;
        let mut base = vec![[0.0f32; 4]; n];
        let mut field = vec![[0.0f32; 4]; n];
        for i in 0..n {
            let x = i as f32;
            base[i] = [
                (x * 0.013).sin().abs() * 0.8 + 0.1,
                (x * 0.031).cos().abs() * 0.7 + 0.15,
                (x * 0.017).sin().abs() * 0.5 + 0.05,
                1.0,
            ];
            field[i] = [
                (x * 0.007).sin(),
                0.2 + (x * 0.011).sin().abs() * 0.3,
                0.3 + (x * 0.019).cos().abs() * 0.2,
                (x * 0.023).sin() * 0.8,
            ];
        }
        for (clarity, structure, emboss) in
            [(15.0, 10.0, 0.0), (-30.0, 20.0, 60.0), (0.0, 0.0, -80.0), (80.0, -50.0, 45.0)]
        {
            let d = crate::adjust::Details { clarity, structure, emboss, ..Default::default() };
            let cc = d.clarity / 100.0 * 0.7;
            let sc = d.structure / 100.0 * 0.95;
            let ek = d.emboss / 100.0 * EMBOSS_GAIN;
            let mut got = vec![[0.0f32; 4]; n];
            details_combine_tile(&mut got, &base, &field, (0, 0), (64, 64), &d);
            for i in 0..n {
                let mut want = [0.0f32; 4];
                details_combine_pixel(
                    &mut want,
                    base[i],
                    field[i],
                    cc,
                    sc,
                    ek,
                    d.needs_clarity(),
                    d.needs_structure(),
                );
                for c in 0..4 {
                    assert!(
                        (got[i][c] - want[c]).abs() < 1e-6,
                        "clarity={clarity} structure={structure} emboss={emboss} i={i} c={c}: {} vs {}",
                        got[i][c],
                        want[c]
                    );
                }
            }
        }
    }
}
