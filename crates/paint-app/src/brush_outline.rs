//! Контур отпечатка-картинки для курсора кисти (как в PhotoCraft, но точнее).
//!
//! Курсор показывает настоящую форму отпечатка — линию уровня 0.5 его альфы, — а не
//! описанный прямоугольник/круг. У PhotoCraft контур трассируется по сетке не крупнее
//! 160 px по большей стороне и упрощается до 512 точек, поэтому у большой кисти дуги
//! превращаются в прямые отрезки. Здесь сетка выборки — до 1024 узлов по большей стороне
//! (не больше 4 узлов на тексель), а допуск упрощения задан в долях радиуса (1e-4), так
//! что контур остаётся гладким при любом размере кисти.
//!
//! Разбор идёт один раз на отпечаток и кэшируется в [`OutlineCache`]; в кадре — только
//! перенос готовых точек и прореживание по экранному шагу (прогиб дуги ≤ 0.1 px).
//! Зависимости от tip_ratio и поворота нет: их применяет отрисовка, поэтому перетаскивание
//! ползунков не пересчитывает контур.

use paint_core::Stamp;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

/// Уровень «половины краски»: граница уверенного отпечатка.
const THRESHOLD: f32 = 127.5;
/// Предел узлов сетки по большей стороне отпечатка (≤ ~1 млн ячеек на разбор).
const MAX_LATTICE: f32 = 1024.0;
/// Мельче исходной картинки незачем: 4 узла на тексель хватает для гладкости.
const MAX_SUPERSAMPLE: f32 = 4.0;
/// Допуск упрощения Douglas-Peucker в единицах радиуса кисти (1 = size / 2).
const TOLERANCE: f32 = 1.0e-4;
/// Предельный допуск упрощения (доли радиуса), если вершин всё ещё больше бюджета.
const MAX_TOLERANCE: f32 = 0.02;
/// Общий бюджет вершин кэшированного контура.
const MAX_POINTS: usize = 4096;
/// Кольцо меньше этой площади (в единицах радиуса²) — шум.
const MIN_AREA: f32 = 1.0e-5;

/// Замкнутые кольца контура в единицах радиуса кисти (1 = size / 2), оси отпечатка:
/// x вправо, y вниз, без tip_ratio и поворота.
pub struct Outline {
    pub rings: Vec<Vec<[f32; 2]>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    ptr: usize,
    width: usize,
    height: usize,
}

enum Slot {
    Ready(Option<Arc<Outline>>),
    /// Разбор идёт в фоновом потоке: кадр не ждёт его и рисует прежнюю рамку.
    Pending(Receiver<Option<Arc<Outline>>>),
}

/// Кэш контуров на отпечаток.
///
/// Разбор отпечатка 1024×1024 — до миллиона ячеек, это заметная работа; чтобы наведение на
/// новую кисть не роняло кадр, первый вызов запускает её в фоновом потоке и сразу отдаёт
/// `None`, а готовый контур забирается на следующем кадре. Дальше — только чтение из кэша.
///
/// Отпечатки из `tips` живут в `TIP_CACHE` paint-core; когда их забывают (`forget_tips`),
/// владелец кэша обязан вызвать [`OutlineCache::clear`] — иначе адрес `Arc<Stamp>` мог бы
/// достаться новому отпечатку и вернулся бы старый контур.
#[derive(Default)]
pub struct OutlineCache {
    map: HashMap<Key, Slot>,
}

impl OutlineCache {
    pub fn clear(&mut self) {
        self.map.clear();
    }

    fn key(stamp: &Arc<Stamp>) -> Key {
        Key { ptr: Arc::as_ptr(stamp) as usize, width: stamp.width, height: stamp.height }
    }

    /// Готовый контур или `None` (ещё считается либо формы нет). Первый вызов для
    /// отпечатка запускает разбор в фоне.
    pub fn get(&mut self, stamp: &Arc<Stamp>) -> Option<Arc<Outline>> {
        let key = Self::key(stamp);
        if let Some(slot) = self.map.get_mut(&key) {
            let state = match slot {
                Slot::Ready(v) => return v.clone(),
                Slot::Pending(rx) => rx.try_recv(),
            };
            return match state {
                Ok(v) => {
                    let out = v.clone();
                    *slot = Slot::Ready(v);
                    out
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    self.map.remove(&key);
                    None
                }
            };
        }
        let (tx, rx) = mpsc::channel();
        let st = stamp.clone();
        let spawned = std::thread::Builder::new()
            .name("tip-outline".into())
            .spawn(move || {
                let _ = tx.send(trace(&st).map(Arc::new));
            })
            .is_ok();
        if !spawned {
            // Поток не завёлся — считаем здесь же, чтобы контур не потерялся.
            let v = trace(stamp).map(Arc::new);
            self.map.insert(key, Slot::Ready(v.clone()));
            return v;
        }
        if self.map.len() >= 1024 {
            self.map.clear();
        }
        self.map.insert(key, Slot::Pending(rx));
        None
    }

    /// Контур для этого отпечатка ещё считается в фоне (кадру стоит попросить перерисовку).
    pub fn pending(&self, stamp: &Arc<Stamp>) -> bool {
        matches!(self.map.get(&Self::key(stamp)), Some(Slot::Pending(_)))
    }
}

/// Трассирует контур отпечатка: кольца в единицах радиуса кисти (см. [`Outline`]).
pub fn trace(stamp: &Stamp) -> Option<Outline> {
    let (w, h) = (stamp.width, stamp.height);
    if w == 0 || h == 0 || stamp.alpha.len() < w * h {
        return None;
    }
    let big = w.max(h) as f32;
    let s = (MAX_LATTICE / big).min(MAX_SUPERSAMPLE);
    // Узлы решётки покрывают тексельный прямоугольник [-0.5, w + 0.5] × [-0.5, h + 0.5]:
    // на его границе альфа уже строго нулевая (края отпечатка гаснут в нуль), поэтому
    // каждый контур замыкается внутри решётки, а край картинки не обрезает форму.
    let nx = ((w as f32 + 1.0) * s).ceil().max(2.0) as usize;
    let ny = ((h as f32 + 1.0) * s).ceil().max(2.0) as usize;
    let (hx, hy) = ((w as f32 + 1.0) / nx as f32, (h as f32 + 1.0) / ny as f32);
    let stride = nx + 1;
    let mut val = vec![0.0f32; stride * (ny + 1)];
    // Узлы решётки: tx = -0.5 + gx·hx (значение альфы 0..255). Внутри картинки (между
    // центрами крайних текселей) билинейная выборка идёт напрямую по массиву, без проверок
    // границ — это ~миллион узлов на крупный отпечаток; крайние узлы идут общим путём.
    let (wf, hf) = (w as f32, h as f32);
    let alpha = &stamp.alpha;
    for gy in 0..=ny {
        let ty = -0.5 + gy as f32 * hy;
        let y = ty - 0.5;
        let row = gy * stride;
        if y < 0.0 || y >= hf - 1.0 {
            for gx in 0..=nx {
                val[row + gx] = sample(stamp, -0.5 + gx as f32 * hx, ty) * 255.0;
            }
            continue;
        }
        let y0 = y.floor() as usize;
        let fy = y - y0 as f32;
        for gx in 0..=nx {
            let tx = -0.5 + gx as f32 * hx;
            let x = tx - 0.5;
            if x < 0.0 || x >= wf - 1.0 {
                val[row + gx] = sample(stamp, tx, ty) * 255.0;
                continue;
            }
            let x0 = x.floor() as usize;
            let fx = x - x0 as f32;
            let i = y0 * w + x0;
            let (a, b) = (alpha[i] as f32, alpha[i + 1] as f32);
            let (c, d) = (alpha[i + w] as f32, alpha[i + w + 1] as f32);
            let top = a + (b - a) * fx;
            let bot = c + (d - c) * fx;
            val[row + gx] = top + (bot - top) * fy;
        }
    }
    let segs = march(&val, nx, ny, stride);
    if segs.is_empty() {
        return None;
    }
    // Узел решётки X — тексельная точка tx = -0.5 + X·hx; в единицах радиуса
    // (большая сторона = диаметр, 2 / big на тексель).
    let (sx, sy) = (2.0 * hx / big, 2.0 * hy / big);
    let (ox, oy) = ((-1.0 - w as f32) / big, (-1.0 - h as f32) / big);
    let mut rings: Vec<Vec<[f32; 2]>> = stitch(&segs, nx, ny)
        .into_iter()
        .map(|r| r.into_iter().map(|[lx, ly]| [lx * sx + ox, ly * sy + oy]).collect())
        .collect();
    rings.retain(|r| area(r) >= MIN_AREA);
    if rings.is_empty() {
        return None;
    }
    rings.sort_by_cached_key(|r| std::cmp::Reverse(area(r).to_bits()));
    // Упрощение с допуском в долях радиуса. Число вершин гладкой кривой при допуске tol
    // растёт как 1/sqrt(tol), поэтому при избытке сырых вершин допуск сразу оценивается
    // из их числа, а не перебором с TOLERANCE: на шумных отпечатках (сотни колец, десятки
    // тысяч вершин) это один-два прохода вместо десятка полных. Гладкие формы (сырых
    // вершин не больше бюджета) остаются на TOLERANCE — точность не меняется.
    let raw_pts: usize = rings.iter().map(Vec::len).sum();
    let mut tol = (TOLERANCE * (raw_pts as f32 / MAX_POINTS as f32).powi(2)).clamp(TOLERANCE, MAX_TOLERANCE);
    let thin: Vec<Vec<[f32; 2]>> = loop {
        let t: Vec<Vec<[f32; 2]>> = rings.iter().map(|r| simplify(r, tol)).collect();
        if t.iter().map(Vec::len).sum::<usize>() <= MAX_POINTS || tol >= MAX_TOLERANCE {
            break t;
        }
        tol = (tol * 1.6).min(MAX_TOLERANCE);
    };
    // Бюджет: сначала самые крупные кольца, мелкие отбрасываются, а не режутся.
    let mut budget = MAX_POINTS;
    let out: Vec<Vec<[f32; 2]>> = thin
        .into_iter()
        .filter(|r| {
            let keep = r.len() >= 3 && r.len() <= budget;
            if keep {
                budget -= r.len();
            }
            keep
        })
        .collect();
    if out.is_empty() || out.iter().flatten().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
        return None;
    }
    Some(Outline { rings: out })
}

/// Билинейная выборка альфы: координаты в текселях (центр пикселя — +0.5), за краем 0.
/// Повторяет `Stamp::sample` из paint-core, чтобы контур шёл по той же картинке, что и кисть.
fn sample(st: &Stamp, u: f32, v: f32) -> f32 {
    let (w, h) = (st.width as f32, st.height as f32);
    let (x, y) = (u - 0.5, v - 0.5);
    if x < -1.0 || y < -1.0 || x >= w || y >= h {
        return 0.0;
    }
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let get = |x: i64, y: i64| -> f32 {
        if x < 0 || y < 0 || x >= st.width as i64 || y >= st.height as i64 {
            0.0
        } else {
            st.alpha[y as usize * st.width + x as usize] as f32
        }
    };
    let a = get(x0, y0) + (get(x0 + 1, y0) - get(x0, y0)) * fx;
    let b = get(x0, y0 + 1) + (get(x0 + 1, y0 + 1) - get(x0, y0 + 1)) * fx;
    (a + (b - a) * fy) * (1.0 / 255.0)
}

/// Площадь кольца (формула шнурков).
fn area(r: &[[f32; 2]]) -> f32 {
    if r.len() < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for i in 0..r.len() {
        let (a, b) = (r[i], r[(i + 1) % r.len()]);
        s += a[0] * b[1] - b[0] * a[1];
    }
    (s * 0.5).abs()
}

/// Отрезок контура: концы `a`/`b` в координатах узлов решётки и рёбра сетки `ea`/`eb`,
/// через которые контур пересекает ячейку.
struct Seg {
    a: [f32; 2],
    b: [f32; 2],
    ea: u32,
    eb: u32,
}

/// Сшивает отрезки в замкнутые кольца. Каждое ребро решётки пересекает контур не больше
/// раза, то есть у ребра не больше двух концов, поэтому связи строятся массивами по номеру
/// ребра — без HashMap и аллокаций на каждый конец (на шумных отпечатках 1024² это сотни
/// тысяч концов). Кольца возвращаются в координатах узлов решётки.
fn stitch(segs: &[Seg], nx: usize, ny: usize) -> Vec<Vec<[f32; 2]>> {
    let edges = nx * (ny + 1) + (nx + 1) * ny;
    let n = segs.len();
    let mut owner = vec![u32::MAX; edges];
    let mut mate = vec![u32::MAX; n * 2];
    for (i, s) in segs.iter().enumerate() {
        for (side, e) in [s.ea, s.eb].into_iter().enumerate() {
            let h = (i * 2 + side) as u32;
            let o = owner[e as usize];
            if o == u32::MAX {
                owner[e as usize] = h;
            } else if mate[o as usize] == u32::MAX {
                // Ребро общее для двух соседних ячеек: их концы — один и тот же узел контура.
                mate[h as usize] = o;
                mate[o as usize] = h;
            }
        }
    }
    let pos = |h: usize| -> [f32; 2] {
        let s = &segs[h / 2];
        if h & 1 == 0 { s.a } else { s.b }
    };
    let mut used = vec![false; n];
    let mut rings = Vec::new();
    for i in 0..n {
        if used[i] {
            continue;
        }
        used[i] = true;
        let start = i * 2;
        let mut ring = vec![pos(start)];
        let mut cur = start;
        let mut closed = false;
        loop {
            let exit = cur ^ 1;
            let m = mate[exit];
            if m == u32::MAX {
                break; // открытый конец (краевой узел не нулевой) — кольцо не замыкается
            }
            if m as usize == start {
                closed = true;
                break;
            }
            let j = m as usize / 2;
            if used[j] {
                break;
            }
            used[j] = true;
            ring.push(pos(exit));
            cur = m as usize;
        }
        if closed && ring.len() >= 3 {
            rings.push(ring);
        }
    }
    rings
}

/// Марширующие квадраты по решётке значений `v` (nx×ny ячеек, узлы 0..=nx × 0..=ny,
/// ширина строки `stride`). Краевые узлы нулевые, поэтому контуры замкнуты. Рёбра сетки
/// нумеруются подряд: сначала `nx·(ny+1)` горизонтальных, затем `(nx+1)·ny` вертикальных.
fn march(v: &[f32], nx: usize, ny: usize, stride: usize) -> Vec<Seg> {
    let at = |x: i64, y: i64| -> f32 { v[y as usize * stride + x as usize] };
    let lerp = |v0: f32, v1: f32, a: (f32, f32), b: (f32, f32)| -> [f32; 2] {
        let t = if (v1 - v0).abs() < 1e-9 { 0.5 } else { ((THRESHOLD - v0) / (v1 - v0)).clamp(0.0, 1.0) };
        [a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t]
    };
    let h_edges = nx * (ny + 1);
    // Горизонтальное ребро (x..x+1, y) и вертикальное (x, y..y+1).
    let eh = |x: usize, y: usize| (y * nx + x) as u32;
    let ev = |x: usize, y: usize| (h_edges + y * (nx + 1) + x) as u32;
    let mut segs: Vec<Seg> = Vec::new();
    for y in 0..ny {
        for x in 0..nx {
            let (xl, yl) = (x as i64, y as i64);
            let (va, vb, vc, vd) = (at(xl, yl), at(xl + 1, yl), at(xl + 1, yl + 1), at(xl, yl + 1));
            let idx = u8::from(va >= THRESHOLD) | (u8::from(vb >= THRESHOLD) << 1) | (u8::from(vc >= THRESHOLD) << 2) | (u8::from(vd >= THRESHOLD) << 3);
            if idx == 0 || idx == 15 {
                continue;
            }
            let (fx, fy) = (x as f32, y as f32);
            let top = lerp(va, vb, (fx, fy), (fx + 1.0, fy));
            let right = lerp(vb, vc, (fx + 1.0, fy), (fx + 1.0, fy + 1.0));
            let bottom = lerp(vd, vc, (fx, fy + 1.0), (fx + 1.0, fy + 1.0));
            let left = lerp(va, vd, (fx, fy), (fx, fy + 1.0));
            let mid = (va + vb + vc + vd) * 0.25 >= THRESHOLD;
            let (et, er, eb, el) = (eh(x, y), ev(x + 1, y), eh(x, y + 1), ev(x, y));
            let mut push = |p: [f32; 2], ep: u32, q: [f32; 2], eq: u32| segs.push(Seg { a: p, b: q, ea: ep, eb: eq });
            match idx {
                1 | 14 => push(top, et, left, el),
                2 | 13 => push(top, et, right, er),
                3 | 12 => push(right, er, left, el),
                4 | 11 => push(right, er, bottom, eb),
                6 | 9 => push(top, et, bottom, eb),
                7 | 8 => push(left, el, bottom, eb),
                5 | 10 => {
                    if (idx == 5) != mid {
                        push(top, et, right, er);
                        push(left, el, bottom, eb);
                    } else {
                        push(top, et, left, el);
                        push(right, er, bottom, eb);
                    }
                }
                _ => {}
            }
        }
    }
    segs
}

/// Douglas-Peucker на замкнутом кольце (разрез в точке, самой далёкой от первой).
fn simplify(ring: &[[f32; 2]], tol: f32) -> Vec<[f32; 2]> {
    if ring.len() <= 4 {
        return ring.to_vec();
    }
    let (mut far, mut best) = (0, 0.0);
    for (i, p) in ring.iter().enumerate().skip(1) {
        let d = (p[0] - ring[0][0]).powi(2) + (p[1] - ring[0][1]).powi(2);
        if d > best {
            best = d;
            far = i;
        }
    }
    let mut open: Vec<[f32; 2]> = ring[far..].to_vec();
    open.push(ring[0]);
    let mut out = Vec::new();
    dp(&ring[..=far], tol, &mut out);
    out.pop();
    dp(&open, tol, &mut out);
    out.pop();
    out
}

/// Итеративный Douglas-Peucker: оставляет точки `pts`, отстоящие от хорды дальше `tol`.
fn dp(pts: &[[f32; 2]], tol: f32, out: &mut Vec<[f32; 2]>) {
    let n = pts.len();
    if n == 0 {
        return;
    }
    if n < 3 {
        out.extend_from_slice(pts);
        return;
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((i, j)) = stack.pop() {
        if j <= i + 1 {
            continue;
        }
        let (mut dmax, mut k) = (0.0f32, i);
        for m in i + 1..j {
            let d = seg_dist2(pts[m], pts[i], pts[j]);
            if d > dmax {
                dmax = d;
                k = m;
            }
        }
        if dmax > tol * tol {
            keep[k] = true;
            stack.push((i, k));
            stack.push((k, j));
        }
    }
    for (i, p) in pts.iter().enumerate() {
        if keep[i] {
            out.push(*p);
        }
    }
}

/// Квадрат расстояния от `p` до отрезка `a`-`b`.
fn seg_dist2(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (abx, aby) = (b[0] - a[0], b[1] - a[1]);
    let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / (abx * abx + aby * aby).max(1e-20)).clamp(0.0, 1.0);
    (p[0] - a[0] - abx * t).powi(2) + (p[1] - a[1] - aby * t).powi(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Круглый отпечаток с мягким (на 2 текселя) антиалиасным краем: альфа = 0.5 ровно на
    /// окружности радиуса `r`. Широкий край нужен, чтобы билинейная выборка не подмешивала
    /// отсечение нулём и тест мерил именно точность трассировки.
    fn disc(n: usize, r: f32) -> Stamp {
        let c = n as f32 * 0.5;
        let alpha = (0..n * n)
            .map(|i| {
                let (x, y) = ((i % n) as f32 + 0.5 - c, (i / n) as f32 + 0.5 - c);
                let d = (x * x + y * y).sqrt();
                ((0.5 + (r - d) * 0.25).clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            })
            .collect();
        Stamp::new(n, n, alpha, None)
    }

    fn max_r(ring: &[[f32; 2]]) -> f32 {
        ring.iter().fold(0.0f32, |m, p| m.max(p[0].hypot(p[1])))
    }

    /// Круглый отпечаток даёт одно кольцо нужного радиуса, гладкое (отклонение от окружности
    /// меньше 1e-3 радиуса — на кисти 2000 px это < 1 px, никаких прямых отрезков).
    #[test]
    fn disc_outline_is_accurate_and_smooth() {
        let st = disc(120, 56.0);
        let o = trace(&st).expect("круглый отпечаток трассируется");
        assert_eq!(o.rings.len(), 1, "одно кольцо");
        let ring = &o.rings[0];
        assert!(ring.len() >= 24, "достаточно точек для гладкости: {}", ring.len());
        let want = 2.0 * 56.0 / 120.0;
        let r = max_r(ring);
        assert!((r - want).abs() < 1e-3, "радиус {r} вместо {want}");
        for p in ring {
            let d = p[0].hypot(p[1]);
            assert!((d - want).abs() < 2e-3, "точка на окружности: {d} vs {want}");
        }
        // Прогиб между соседними вершинами: хорда L на окружности радиуса R даёт L²/(8R).
        let mut worst = 0.0f32;
        for i in 0..ring.len() {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            let l = (a[0] - b[0]).hypot(a[1] - b[1]);
            worst = worst.max(l * l / (8.0 * want));
        }
        assert!(worst < 5e-4, "прогиб дуги {worst} радиуса — слишком грубо");
    }

    /// Форма важнее круга: у звезды пять вершин и пять впадин, а не рамка и не круг.
    #[test]
    fn star_tip_keeps_its_points() {
        // Пятиконечная звезда: полярный радиус 56 на вершинах, 24 во впадинах, край мягкий.
        let n = 128usize;
        let c = n as f32 * 0.5;
        let mut alpha = vec![0u8; n * n];
        for y in 0..n {
            for x in 0..n {
                let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
                let ang = dy.atan2(dx) + std::f32::consts::FRAC_PI_2;
                let sector = (ang.rem_euclid(std::f32::consts::TAU) / (std::f32::consts::TAU / 5.0)).rem_euclid(1.0);
                let t = (sector - 0.5).abs() * 2.0; // 0 на вершине, 1 во впадине
                let rr = 56.0 + (24.0 - 56.0) * t;
                alpha[y * n + x] = ((0.5 + (rr - dx.hypot(dy)) * 0.25).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
        let o = trace(&Stamp::new(n, n, alpha, None)).expect("звезда трассируется");
        assert_eq!(o.rings.len(), 1);
        let ring = &o.rings[0];
        let want_peak = 2.0 * 56.0 / 128.0;
        let want_valley = 2.0 * 24.0 / 128.0;
        let tau = std::f32::consts::TAU;
        // В окне ±6° вокруг луча: у вершины радиус максимален, у впадины — минимален.
        let within = |dir: f32, take_max: bool| -> f32 {
            let d = [dir.cos(), dir.sin()];
            ring.iter()
                .filter(|p| {
                    let ang = p[1].atan2(p[0]);
                    let diff = (ang - dir + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI;
                    diff.abs() <= 6f32.to_radians()
                })
                .fold(if take_max { 0.0f32 } else { f32::MAX }, |m, p| {
                    let r = p[0] * d[0] + p[1] * d[1];
                    if take_max { m.max(r) } else { m.min(r) }
                })
        };
        for k in 0..5 {
            // Вершина полярной звезды — при угле atan2 = -54° + k·72°, впадина — +36°.
            let a = -54f32.to_radians() + k as f32 * tau / 5.0;
            let peak = within(a, true);
            assert!((peak - want_peak).abs() < 0.02, "вершина {k}: {peak} вместо {want_peak}");
            let valley = within(a + tau / 10.0, false);
            assert!((valley - want_valley).abs() < 0.02, "впадина {k}: {valley} вместо {want_valley}");
        }
    }

    /// Пустой отпечаток и отпечаток нулевого размера не дают контура (курсор берёт рамку/круг).
    #[test]
    fn blank_and_hostile_stamps_have_no_outline() {
        assert!(trace(&Stamp::new(8, 8, vec![0; 64], None)).is_none());
        assert!(trace(&Stamp::new(0, 0, Vec::new(), None)).is_none());
        assert!(trace(&Stamp::new(4, 4, vec![0; 3], None)).is_none());
        // Краска до самого края картинки всё равно замыкается (за краем альфа нулевая).
        let full = trace(&Stamp::new(16, 16, vec![255; 256], None)).expect("сплошной квадрат");
        assert_eq!(full.rings.len(), 1);
        let xs: Vec<f32> = full.rings[0].iter().map(|p| p[0]).collect();
        let min = xs.iter().cloned().fold(f32::MAX, f32::min);
        let max = xs.iter().cloned().fold(f32::MIN, f32::max);
        // Квадрат во всю картинку: сторона от -1 до +1 радиуса (углы слегка скошены
        // билинейной выборкой — как и у настоящего отпечатка).
        assert!((min + 1.0).abs() < 0.02 && (max - 1.0).abs() < 0.02, "квадрат во всю картинку: {min}..{max}");
    }

    /// Неквадратный отпечаток сохраняет пропорции: большая сторона = диаметр кисти.
    #[test]
    fn non_square_tip_keeps_aspect() {
        let (w, h) = (64usize, 32usize);
        let alpha = (0..w * h).map(|i| if i % w >= 4 && i % w < 60 && i / w >= 4 && i / w < 28 { 255 } else { 0 }).collect();
        let o = trace(&Stamp::new(w, h, alpha, None)).expect("прямоугольник");
        let (mut x0, mut x1, mut y0, mut y1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
        for p in &o.rings[0] {
            (x0, x1) = (x0.min(p[0]), x1.max(p[0]));
            (y0, y1) = (y0.min(p[1]), y1.max(p[1]));
        }
        assert!((x1 - x0 - 2.0 * 56.0 / 64.0).abs() < 0.03, "ширина {}", x1 - x0);
        assert!((y1 - y0 - 2.0 * 24.0 / 64.0).abs() < 0.03, "высота {}", y1 - y0);
        assert!((x0 + x1).abs() < 0.02 && (y0 + y1).abs() < 0.02, "центр в нуле: {x0}..{x1}, {y0}..{y1}");
    }

    /// Синхронно доводит фоновый разбор до конца: для тестов и замеров.
    fn wait_outline(cache: &mut OutlineCache, st: &Arc<Stamp>) -> Option<Arc<Outline>> {
        for _ in 0..5000 {
            if let Some(o) = cache.get(st) {
                return Some(o);
            }
            if !cache.pending(st) {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("контур не посчитан за 5 с");
    }

    /// Первый вызов не блокирует кадр (отдаёт None, разбор идёт в фоне), затем контур
    /// берётся из кэша тем же экземпляром; clear() его забывает.
    #[test]
    fn cache_reuses_and_clears() {
        let mut cache = OutlineCache::default();
        let st = Arc::new(disc(48, 20.0));
        assert!(cache.get(&st).is_none(), "первый вызов не ждёт разбор");
        assert!(cache.pending(&st), "разбор запущен в фоне");
        let a = wait_outline(&mut cache, &st).expect("контур");
        assert!(!cache.pending(&st));
        let b = cache.get(&st).expect("контур из кэша");
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!Arc::ptr_eq(&a, &Arc::new(trace(&st).unwrap())));
        cache.clear();
        assert!(cache.map.is_empty());
        assert!(cache.get(&st).is_none(), "после clear первый вызов снова фоновый");
        let c = wait_outline(&mut cache, &st).expect("контур после clear");
        assert!(!Arc::ptr_eq(&a, &c));
        // Пустой отпечаток тоже проходит через фон и запоминается как «формы нет».
        let blank = Arc::new(Stamp::new(8, 8, vec![0; 64], None));
        assert!(wait_outline(&mut cache, &blank).is_none());
        assert!(cache.map.contains_key(&OutlineCache::key(&blank)));
        assert!(cache.get(&blank).is_none());
    }

    /// Замер по настоящим отпечаткам из `assets/tips` (репозиторий) и пользовательской
    /// папки `%APPDATA%/GrazySAI/tips`: время фонового разбора, число колец/вершин и сколько
    /// вершин реально уходит в кадр при кисти 2000 px. Не входит в набор:
    /// `cargo test [--release] -p paint-app --bin GrazySAI real_tips_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_tips_probe() {
        let mut dirs = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/tips")];
        if let Ok(appdata) = std::env::var("APPDATA") {
            dirs.push(std::path::PathBuf::from(appdata).join("GrazySAI").join("tips"));
        }
        dirs.retain(|d| d.is_dir());
        let mut worst_ms = 0.0f32;
        let mut worst_name = String::new();
        let mut total = 0usize;
        let mut slowest: Vec<(f32, String)> = Vec::new();
        let mut first_call_worst = std::time::Duration::ZERO;
        let mut cache = OutlineCache::default();
        for d in dirs {
            let mut files: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "png")).collect();
            files.sort();
            for p in files {
                let Ok((w, h, rgba)) = paint_core::io::decode_png(&std::fs::read(&p).unwrap()) else { continue };
                let st = std::sync::Arc::new(Stamp::from_rgba(w as usize, h as usize, &rgba));
                // Стоимость вызова из кадра: первый не должен блокировать, готовый — не копируется.
                let t0 = std::time::Instant::now();
                let _ = cache.get(&st);
                first_call_worst = first_call_worst.max(t0.elapsed());
                assert!(cache.pending(&st) || cache.get(&st).is_some());
                let _ = wait_outline(&mut cache, &st);
                cache.clear();
                let t1 = std::time::Instant::now();
                let o = trace(&st);
                let ms = t1.elapsed().as_secs_f32() * 1000.0;
                total += 1;
                slowest.push((ms, format!("{} ({}x{})", p.file_name().unwrap().to_string_lossy(), w, h)));
                if ms > worst_ms {
                    worst_ms = ms;
                    worst_name = format!("{} ({}x{})", p.file_name().unwrap().to_string_lossy(), w, h);
                }
                let Some(o) = o else { println!("NONE {} ({}x{})", p.file_name().unwrap().to_string_lossy(), w, h); continue };
                // Сколько вершин уйдёт в кадр при размере кисти 2000 px (радиус 1000): шаг ~28 px.
                let step = (0.8f32 * 1000.0).sqrt();
                let drawn: usize = o.rings.iter().map(|r| { let mut n = 0usize; let mut last: Option<[f32;2]> = None; for &q in r { if last.is_none_or(|l| ((q[0]-l[0])*1000.0).hypot((q[1]-l[1])*1000.0) >= step) { n += 1; last = Some(q); } } n }).sum();
                let pts: usize = o.rings.iter().map(Vec::len).sum();
                if o.rings.len() != 1 || pts > 1200 || ms > 12.0 {
                    println!("TIP {} ({}x{}) ms={ms:.1} rings={} cached_pts={pts} screen_pts@2000={drawn}", p.file_name().unwrap().to_string_lossy(), w, h, o.rings.len());
                }
            }
        }
        slowest.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (ms, name) in slowest.iter().take(5) {
            println!("SLOW {ms:.1}ms {name}");
        }
        println!("PROBE total={total} worst={worst_ms:.1}ms {worst_name} main_thread_first_call_worst={:?}", first_call_worst);
    }

    /// Стоимость готового контура: первый вызов (запуск фонового разбора) не должен
    /// блокировать кадр, повторные — только чтение кэша; сам разбор меряется отдельно.
    /// Печатает замеры при --nocapture.
    #[test]
    fn trace_cost_probe() {
        let st = Arc::new(disc(512, 240.0));
        let mut cache = OutlineCache::default();
        let t0 = std::time::Instant::now();
        let first = cache.get(&st);
        let first_call = t0.elapsed();
        assert!(first.is_none() && cache.pending(&st));
        let o = wait_outline(&mut cache, &st).expect("контур");
        let t1 = std::time::Instant::now();
        for _ in 0..1000 {
            let _ = cache.get(&st);
        }
        let cached = t1.elapsed() / 1000;
        let t2 = std::time::Instant::now();
        let direct = trace(&st);
        let trace_ms = t2.elapsed();
        assert!(direct.is_some());
        println!("OUTLINE_COST first_call={:?} trace_512={:?} cached_lookup={:?} rings={} points={}", first_call, trace_ms, cached, o.rings.len(), o.rings.iter().map(Vec::len).sum::<usize>());
    }
}
