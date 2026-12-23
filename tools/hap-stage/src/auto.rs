//! 自動設定場次：由舞台模型、input 圖（整張展開圖）、output 圖（每面螢幕一張）推出螢幕與貼圖座標。
//!
//! 1. output 圖給出像素尺寸、外形（去背後）與檔名關鍵字
//! 2. 在 input 裡找出每張 output 的位置與方向
//! 3. 模型零件以「貼圖座標的外形」或「攤平後的外形」比對 output；外形相同的（例如三座橋）用 input 的相對位置分辨
use crate::hap::Res;
use crate::manual::Manual;
use crate::stage::{Piece, Screen, Stage};
use crate::view::{cross, dot, norm, sub, V3};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const IMAGES: [&str; 7] = ["png", "jpg", "jpeg", "webp", "tif", "tiff", "bmp"];

pub fn is_image(p: &Path) -> bool { p.extension().is_some_and(|e| IMAGES.iter().any(|x| e.eq_ignore_ascii_case(x))) }

/// 縮小後的圖與外形
pub struct Pic {
    pub path: PathBuf,
    pub w: u32,
    pub h: u32,
    pub gw: usize,
    pub gh: usize,
    pub rgba: Vec<u8>,
    pub mask: Vec<bool>, // 屬於螢幕的範圍
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sure { Yes, Check, No }

pub struct Found { pub screen: usize, pub sure: Sure, pub text: String }

pub struct Outcome { pub stage: Stage, pub found: Vec<Found>, pub guides: Vec<(u32, u32, Vec<u8>)>, pub note: String }

impl Pic {
    fn load(path: &Path, longest: u32) -> Res<Pic> {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut r = image::ImageReader::open(path).and_then(|r| r.with_guessed_format()).map_err(|e| format!("{name}：無法讀取：{e}"))?;
        r.no_limits();
        let img = r.decode().map_err(|e| format!("{name}：無法讀取：{e}"))?;
        let (w, h) = (img.width(), img.height());
        let k = (longest as f32 / w.max(h) as f32).min(1.);
        let (gw, gh) = (((w as f32 * k) as u32).max(2), ((h as f32 * k) as u32).max(2));
        let small = img.thumbnail_exact(gw, gh).into_rgba8().into_raw();
        let mut p = Pic { path: path.into(), w, h, gw: gw as usize, gh: gh as usize, rgba: small, mask: vec![] };
        p.outline();
        Ok(p)
    }

    /// 切出一塊；r 是格子，real 是實際像素的左、上、寬、高
    pub fn part(&self, r: [usize; 4], real: [f32; 4]) -> Pic {
        let rgba = (r[1]..r[1] + r[3]).flat_map(|y| self.rgba[(y * self.gw + r[0]) * 4..(y * self.gw + r[0] + r[2]) * 4].iter().copied()).collect();
        Pic { path: self.path.clone(), w: real[2].round() as u32, h: real[3].round() as u32, gw: r[2], gh: r[3], rgba, mask: vec![true; r[2] * r[3]] }
    }

    /// 透明，或從邊緣連進來的單一灰階底色，都不算螢幕
    fn outline(&mut self) {
        let (w, h) = (self.gw, self.gh);
        let px = |i: usize| [self.rgba[i * 4], self.rgba[i * 4 + 1], self.rgba[i * 4 + 2]];
        self.mask = self.rgba.chunks_exact(4).map(|p| p[3] >= 128).collect();
        if self.mask.iter().filter(|x| !**x).count() * 200 > w * h { return }
        let gray = |c: [u8; 3]| c.iter().max().unwrap() - c.iter().min().unwrap() < 14;
        let edge: Vec<usize> = (0..w).flat_map(|x| [x, x + (h - 1) * w]).chain((0..h).flat_map(|y| [y * w, y * w + w - 1])).collect();
        // 邊緣最常見的灰階色
        let mut count: HashMap<[u8; 3], usize> = HashMap::new();
        for &i in &edge { let c = px(i); if gray(c) { *count.entry(c.map(|v| v / 8)).or_default() += 1 } }
        let Some((&bg, _)) = count.iter().max_by_key(|c| c.1).filter(|c| c.1 * 50 > edge.len()) else { return };
        let near = |i: usize| { let c = px(i); gray(c) && c.iter().zip(bg).all(|(a, b)| (*a as i32 - (b as i32 * 8 + 4)).abs() <= 13) };
        let mut todo: Vec<usize> = edge.into_iter().filter(|&i| near(i)).collect();
        while let Some(i) = todo.pop() {
            if !self.mask[i] || !near(i) { continue }
            self.mask[i] = false;
            let (x, y) = (i % w, i / w);
            if x > 0 { todo.push(i - 1) }
            if x + 1 < w { todo.push(i + 1) }
            if y > 0 { todo.push(i - w) }
            if y + 1 < h { todo.push(i + w) }
        }
        // 被圍在裡面、同樣底色的大塊空洞也不算；底色上的小字也去掉
        let holes = blobs(w, h, |i| self.mask[i] && near(i));
        for c in holes { if c.len() * 200 > w * h { for i in c { self.mask[i] = false } } }
        let specks = blobs(w, h, |i| self.mask[i]);
        for c in specks { if c.len() * 400 < w * h { for i in c { self.mask[i] = false } } }
        // 全部被當成底色時，視為整張都是螢幕
        if self.mask.iter().filter(|x| **x).count() * 20 < w * h { self.mask.fill(true) }
    }

    /// 重新取樣成 w×h 格，回傳每格平均色與屬於螢幕的比例
    fn grid(&self, w: usize, h: usize) -> Vec<[f32; 4]> {
        let span = |i: usize, n: usize, g: usize| { let a = i * g / n; (a, ((i + 1) * g).div_ceil(n).clamp(a + 1, g)) };
        (0..w * h).map(|i| {
            let ((x0, x1), (y0, y1)) = (span(i % w, w, self.gw), span(i / w, h, self.gh));
            let (mut s, mut n) = ([0f32; 4], 0f32);
            for y in y0..y1 { for x in x0..x1 {
                let k = y * self.gw + x;
                n += 1.;
                if self.mask[k] { for c in 0..3 { s[c] += self.rgba[k * 4 + c] as f32 } s[3] += 1. }
            } }
            [s[0] / s[3].max(1.), s[1] / s[3].max(1.), s[2] / s[3].max(1.), s[3] / n]
        }).collect()
    }

    /// 螢幕範圍的外框（0–1）：左、上、右、下
    fn bounds(&self) -> [f32; 4] {
        let (mut a, mut b, mut c, mut d) = (self.gw, self.gh, 0, 0);
        for i in (0..self.mask.len()).filter(|&i| self.mask[i]) { let (x, y) = (i % self.gw, i / self.gw); a = a.min(x); b = b.min(y); c = c.max(x + 1); d = d.max(y + 1) }
        [a as f32 / self.gw as f32, b as f32 / self.gh as f32, c as f32 / self.gw as f32, d as f32 / self.gh as f32]
    }

    /// 外框內 n×n 格的外形；r 是左、上、右、下
    fn shape(&self, r: [f32; 4], n: usize) -> Vec<bool> {
        (0..n * n).map(|i| {
            let (u, v) = (((i % n) as f32 + 0.5) / n as f32, ((i / n) as f32 + 0.5) / n as f32);
            let x = ((r[0] + u * (r[2] - r[0])) * self.gw as f32) as usize;
            let y = ((r[1] + v * (r[3] - r[1])) * self.gh as f32) as usize;
            self.mask[y.min(self.gh - 1) * self.gw + x.min(self.gw - 1)]
        }).collect()
    }
}

/// 相連的格子分成一塊一塊
pub fn blobs(w: usize, h: usize, on: impl Fn(usize) -> bool) -> Vec<Vec<usize>> {
    let (mut seen, mut out) = (vec![false; w * h], vec![]);
    for s in 0..w * h {
        if seen[s] || !on(s) { continue }
        seen[s] = true;
        let mut c = vec![s];
        let mut k = 0;
        while k < c.len() {
            let i = c[k];
            k += 1;
            let (x, y) = (i % w, i / w);
            for j in [(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)].into_iter().flatten() {
                if !seen[j] && on(j) { seen[j] = true; c.push(j) }
            }
        }
        out.push(c);
    }
    out
}

// ---------- 在 input 裡找 output ----------

/// 順時針轉 r 個 90 度
fn turn_grid(g: &[[f32; 4]], w: usize, h: usize, r: u8) -> (Vec<[f32; 4]>, usize, usize) {
    let (nw, nh) = if r % 2 == 0 { (w, h) } else { (h, w) };
    ((0..nw * nh).map(|i| {
        let (x, y) = (i % nw, i / nw);
        let (sx, sy) = match r % 4 { 0 => (x, y), 1 => (y, h - 1 - x), 2 => (w - 1 - x, h - 1 - y), _ => (w - 1 - y, x) };
        g[sy * w + sx]
    }).collect(), nw, nh)
}

struct Template { inside: Vec<(isize, isize, [f32; 3])>, ring: Vec<(isize, isize, [f32; 3])>, w: usize, h: usize }

fn template(g: &[[f32; 4]], w: usize, h: usize) -> Template {
    let on = |x: isize, y: isize| x >= 0 && y >= 0 && x < w as isize && y < h as isize && g[y as usize * w + x as usize][3] > 0.6;
    let (mut inside, mut ring, mut seen) = (vec![], vec![], HashSet::new());
    for y in 0..h as isize { for x in 0..w as isize {
        if !on(x, y) { continue }
        let c = g[y as usize * w + x as usize];
        let c = [c[0], c[1], c[2]];
        inside.push((x, y, c));
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] { if !on(x + dx, y + dy) && seen.insert((x + dx, y + dy)) { ring.push((x + dx, y + dy, c)) } }
    } }
    // 打散順序，不像的位置可以提早放棄
    let n = inside.len();
    let step = (n as f32 * 0.618) as usize | 1;
    let gcd = |mut a: usize, mut b: usize| { while b > 0 { (a, b) = (b, a % b) } a };
    let step = (step..).find(|&s| gcd(s, n.max(1)) == 1).unwrap();
    let inside = (0..n).map(|i| inside[i * step % n]).collect();
    Template { inside, ring, w, h }
}

/// 0–1：顏色有多像，加上輪廓外是否真的變色
fn fit(t: &Template, g: &[[f32; 4]], w: usize, h: usize, x: isize, y: isize, floor: f32) -> f32 {
    let at = |a: isize, b: isize| if a < 0 || b < 0 || a >= w as isize || b >= h as isize { None } else { let c = g[b as usize * w + a as usize]; (c[3] > 0.4).then_some([c[0], c[1], c[2]]) };
    let far = |p: Option<[f32; 3]>, c: &[f32; 3]| p.map_or(255., |p| (0..3).map(|k| (p[k] - c[k]).abs()).sum::<f32>() / 3.);
    let n = t.inside.len() as f32;
    let limit = (1. - (floor - 0.25) / 0.75) * 90. * n;
    let mut s = 0.;
    for (i, (a, b, c)) in t.inside.iter().enumerate() { s += far(at(x + a, y + b), c).min(120.); if i % 64 == 0 && s > limit { return 0. } }
    let edge = t.ring.iter().filter(|(a, b, c)| far(at(x + a, y + b), c) > 24.).count() as f32 / t.ring.len().max(1) as f32;
    (1. - s / n / 90.).max(0.) * 0.75 + edge * 0.25
}

/// output 在 input 裡的位置，單位是 output 的像素
#[derive(Clone, Copy, Debug)]
pub struct Spot { pub turn: u8, pub x: f32, pub y: f32, pub w: f32, pub h: f32, pub score: f32 }

struct Finder<'a> { input: &'a Pic, k: f32 } // k：input 是原尺寸的幾倍

impl Finder<'_> {
    fn grid(&self, cell: f32) -> (Vec<[f32; 4]>, usize, usize) {
        let (w, h) = ((self.input.w as f32 / self.k / cell).round().max(1.) as usize, (self.input.h as f32 / self.k / cell).round().max(1.) as usize);
        (self.input.grid(w, h), w, h)
    }

    /// 最像的幾個位置
    fn search(&self, o: &Pic, cell: f32, g: &(Vec<[f32; 4]>, usize, usize), keep: usize) -> Vec<Spot> {
        let (w, h) = ((o.w as f32 / cell).round().max(1.) as usize, (o.h as f32 / cell).round().max(1.) as usize);
        let small = o.grid(w, h);
        let mut all: Vec<Spot> = vec![];
        for turn in 0..4 {
            let (t, tw, th) = turn_grid(&small, w, h, turn);
            let t = template(&t, tw, th);
            if t.inside.is_empty() || tw > g.1 + 1 || th > g.2 + 1 { continue }
            let mut best: Vec<Spot> = vec![];
            for y in -1..=(g.2 as isize - th as isize + 1) { for x in -1..=(g.1 as isize - tw as isize + 1) {
                let floor = if best.len() < keep { 0.4 } else { best[keep - 1].score };
                let score = fit(&t, &g.0, g.1, g.2, x, y, floor);
                if score <= floor { continue }
                let s = Spot { turn, x: x as f32 * cell, y: y as f32 * cell, w: tw as f32 * cell, h: th as f32 * cell, score };
                // 相鄰的只留最好的
                if let Some(i) = best.iter().position(|b| (b.x - s.x).abs() < cell * 2.5 && (b.y - s.y).abs() < cell * 2.5) { if best[i].score < score { best[i] = s } } else { best.push(s) }
                best.sort_by(|a, b| b.score.total_cmp(&a.score));
                best.truncate(keep);
            } }
            all.extend(best);
        }
        all.sort_by(|a, b| b.score.total_cmp(&a.score));
        all.truncate(keep);
        all
    }

    /// 用較細的格子在附近微調，並重新評分
    fn refine(&self, o: &Pic, s: Spot, cell: f32, g: &(Vec<[f32; 4]>, usize, usize), reach: isize) -> Spot {
        let (w, h) = ((o.w as f32 / cell).round().max(1.) as usize, (o.h as f32 / cell).round().max(1.) as usize);
        let (t, tw, th) = turn_grid(&o.grid(w, h), w, h, s.turn);
        let t = template(&t, tw, th);
        let (cx, cy) = ((s.x / cell).round() as isize, (s.y / cell).round() as isize);
        let mut best = Spot { score: 0., ..s };
        for y in cy - reach..=cy + reach { for x in cx - reach..=cx + reach {
            let score = fit(&t, &g.0, g.1, g.2, x, y, best.score);
            if score > best.score { best = Spot { turn: s.turn, x: x as f32 * cell, y: y as f32 * cell, w: t.w as f32 * cell, h: t.h as f32 * cell, score } }
        } }
        best
    }
}

/// input 縮放倍率：用最大的三張 output 試出來；怎麼縮都不像就回傳 None
fn input_scale(input: &Pic, outs: &[Pic]) -> Option<f32> {
    let mut big: Vec<&Pic> = outs.iter().collect();
    big.sort_by_key(|o| std::cmp::Reverse(o.w as u64 * o.h as u64));
    big.truncate(3);
    let weight = |o: &Pic| (o.w as f32 * o.h as f32).sqrt();
    let full: f32 = big.iter().map(|o| weight(o)).sum();
    // 先用粗格子找位置，需要時再到細格子上微調
    let score = |k: f32, fine: bool| -> f32 {
        big.iter().map(|o| {
            let cell = o.w.max(o.h) as f32 / 16.;
            let f = Finder { input, k };
            let spots = f.search(o, cell, &f.grid(cell), if fine { 3 } else { 1 });
            let best = if fine { let g = f.grid(cell / 5.); spots.iter().map(|s| f.refine(o, *s, cell / 5., &g, 5).score).fold(0., f32::max) } else { spots.first().map_or(0., |s| s.score) };
            best * weight(o)
        }).sum::<f32>() / full
    };
    let run = |list: &[f32], fine: bool| -> Vec<(f32, f32)> {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut v: Vec<(f32, f32)> = std::thread::scope(|s| {
            let h: Vec<_> = (0..std::thread::available_parallelism().map_or(4, |n| n.get())).map(|_| s.spawn(|| {
                let mut v = vec![];
                while let Some(&k) = list.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) { v.push((k, score(k, fine))) }
                v
            })).collect();
            h.into_iter().flat_map(|h| h.join().unwrap()).collect()
        });
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.total_cmp(&a.0)));
        v
    };
    // input 至少要放得下大部分 output
    let (area, sum) = (input.w as f32 * input.h as f32, outs.iter().map(|o| o.w as f32 * o.h as f32).sum::<f32>());
    let (lo, hi) = ((area / sum / 8.).sqrt().min(1.), (area / sum / 0.45).sqrt());
    let mut list = if hi >= 1. { vec![1.] } else { vec![] };
    let mut k = hi.min(1.5);
    while k >= lo { list.push(k); k *= 0.965 }
    let coarse = run(&list, false);
    let top = coarse.first()?;
    if top.1 < 0.5 { return None }
    let tries: Vec<f32> = coarse.iter().take(3).flat_map(|c| (-4..=4).map(|i| c.0 * (1. + i as f32 * 0.006))).chain((hi >= 1.).then_some(1.)).collect();
    let (b, s) = run(&tries, true)[0];
    if std::env::var_os("HAP_AUTO_LOG").is_some() { eprintln!("scale {b} score {s:.3} coarse {:?}", &coarse[..3.min(coarse.len())]) }
    (s > 0.6).then_some(if (b - 1.).abs() < 0.012 { 1. } else { b })
}

/// 每張 output 在 input 裡的位置；同一個位置不會給兩張
pub fn locate(input: &Pic, outs: &[Pic]) -> (f32, Vec<Option<Spot>>) {
    let Some(k) = input_scale(input, outs) else { return (1., vec![None; outs.len()]) };
    let f = Finder { input, k };
    let coarse = (input.w.max(input.h) as f32 / k / 260.).max(8.);
    let (g1, g2) = (f.grid(coarse), f.grid(coarse / 4.));
    let mut all: Vec<(usize, Spot)> = std::thread::scope(|s| {
        let h: Vec<_> = outs.iter().enumerate().map(|(i, o)| {
            let (f, g1, g2) = (&f, &g1, &g2);
            s.spawn(move || f.search(o, coarse, g1, 8).into_iter().map(|p| (i, f.refine(o, p, coarse / 4., g2, 6))).collect::<Vec<_>>())
        }).collect();
        h.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    all.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
    let mut out: Vec<Option<Spot>> = vec![None; outs.len()];
    for (i, s) in all {
        let clash = out.iter().flatten().any(|b| {
            let w = (s.x + s.w).min(b.x + b.w) - s.x.max(b.x);
            let h = (s.y + s.h).min(b.y + b.h) - s.y.max(b.y);
            w > 0. && h > 0. && w * h > 0.6 * (s.w * s.h).max(b.w * b.h)
        });
        if s.score > 0.6 && out[i].is_none() && !clash { out[i] = Some(s) }
    }
    (k, out)
}

// ---------- 模型零件 ----------

const N: usize = 72;

fn at(q: &[f32]) -> V3 { [q[0], q[1], q[2]] }

/// 把三角形塗到 n×n 格（座標 0–1）
fn paint(tri: impl Iterator<Item = [[f32; 2]; 3]>, n: usize) -> Vec<bool> {
    let mut g = vec![false; n * n];
    for t in tri {
        let t = t.map(|p| p.map(|x| x * n as f32));
        let area = (t[1][0] - t[0][0]) * (t[2][1] - t[0][1]) - (t[1][1] - t[0][1]) * (t[2][0] - t[0][0]);
        if area.abs() < 1e-6 { continue }
        let lim = |k: usize| { let v = t.map(|p| p[k]); (v.iter().copied().fold(f32::MAX, f32::min).floor().max(0.) as usize, (v.iter().copied().fold(f32::MIN, f32::max).ceil().max(0.) as usize).min(n)) };
        let ((x0, x1), (y0, y1)) = (lim(0), lim(1));
        for y in y0..y1 { for x in x0..x1 {
            let p = [x as f32 + 0.5, y as f32 + 0.5];
            let e = |a: [f32; 2], b: [f32; 2]| ((b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])) * area.signum();
            if e(t[0], t[1]) >= -1e-4 && e(t[1], t[2]) >= -1e-4 && e(t[2], t[0]) >= -1e-4 { g[y * n + x] = true }
        } }
    }
    g
}

fn iou(a: &[bool], b: &[bool]) -> f32 {
    let (i, u) = a.iter().zip(b).fold((0, 0), |s, (a, b)| (s.0 + (*a && *b) as usize, s.1 + (*a || *b) as usize));
    i as f32 / u.max(1) as f32
}

/// 一個零件的量測結果
struct Part {
    unit: Option<[f32; 2]>, // 貼圖座標 0→1 對應幾公尺（橫、直）
    plane: Option<(V3, f32)>, // 平的零件：法線與距離
    flat: bool,             // 水平
    area: f32,
}

fn measure(p: &Piece) -> Part {
    let (mut nsum, mut area) = ([0f32; 3], 0.);
    let (mut lu, mut lv): (Vec<(f32, f32)>, Vec<(f32, f32)>) = (vec![], vec![]);
    for t in p.vertices.chunks_exact(15) {
        let (a, e, f) = (at(t), sub(at(&t[5..]), at(t)), sub(at(&t[10..]), at(t)));
        let _ = a;
        let c = cross(e, f);
        let s = dot(nsum, c).signum();
        for k in 0..3 { nsum[k] += c[k] * if s < 0. { -1. } else { 1. } }
        area += dot(c, c).sqrt() / 2.;
        let (u1, v1, u2, v2) = (t[8] - t[3], t[9] - t[4], t[13] - t[3], t[14] - t[4]);
        let d = u1 * v2 - u2 * v1;
        if d.abs() < 1e-7 { continue }
        let pu: V3 = [0, 1, 2].map(|k| (e[k] * v2 - f[k] * v1) / d);
        let pv: V3 = [0, 1, 2].map(|k| (f[k] * u1 - e[k] * u2) / d);
        lu.push((dot(pu, pu).sqrt(), d.abs()));
        lv.push((dot(pv, pv).sqrt(), d.abs()));
    }
    // 以貼圖面積加權的中位數
    let mid = |v: &mut Vec<(f32, f32)>| {
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (half, mut s) = (v.iter().map(|x| x.1).sum::<f32>() / 2., 0.);
        v.iter().find(|x| { s += x.1; s >= half }).map(|x| x.0)
    };
    let unit = if p.mapped { mid(&mut lu).zip(mid(&mut lv)).map(|(a, b)| [a, b]) } else { None };
    let mut n = norm(nsum);
    if n[1].abs() > 0.3 { if n[1] < 0. { n = n.map(|x| -x) } } else if n[2] < -0.01 { n = n.map(|x| -x) }
    let ds: Vec<f32> = p.vertices.chunks_exact(5).map(|q| dot(at(q), n)).collect();
    let (lo, hi) = ds.iter().fold((f32::MAX, f32::MIN), |a, &d| (a.0.min(d), a.1.max(d)));
    Part { unit, plane: (hi - lo < 0.05).then_some((n, (lo + hi) / 2.)), flat: n[1] > 0.95 && hi - lo < 0.3, area }
}

/// 正面看過去的平面座標（公尺，y 向下）；水平面由上往下看，上方是舞台後方
fn axes(n: V3) -> (V3, V3) {
    let right = if n[1] > 0.95 { [1., 0., 0.] } else { norm(cross([0., 1., 0.], n)) };
    (right, cross(n, right).map(|x| -x))
}

struct Group { right: V3, down: V3, parts: Vec<usize>, boxes: Vec<[f32; 4]>, floor: bool }

#[derive(Clone)]
struct Candidate {
    out: usize,
    parts: Vec<usize>,
    uv: Vec<Vec<[f32; 2]>>, // 每個零件每個頂點的新貼圖座標
    score: f32,
    place: Option<(u8, f32, f32)>, // 地面候選：output 轉幾個 90 度放在地上、中心位置（公尺）
    order: bool, // 只靠名稱順序排的
    pitch: f32,
}

/// (u,v) 是 output 圖上的位置，轉到地面後的位置
fn turn_uv(p: [f32; 2], r: u8) -> [f32; 2] { (0..r % 4).fold(p, |[u, v], _| [1. - v, u]) }

pub fn tokens(s: &str) -> Vec<String> {
    let (mut out, mut last) = (vec![String::new()], 0);
    for c in s.to_lowercase().chars() {
        let kind = if c.is_ascii_digit() { 1 } else if c.is_alphanumeric() { 2 } else { 0 };
        if kind != last { out.push(String::new()) }
        if kind > 0 { out.last_mut().unwrap().push(c) }
        last = kind;
    }
    out.into_iter().filter(|t| !t.is_empty()).map(|t| { let s = t.trim_start_matches('0'); if s.is_empty() { t } else { s.into() } }).collect()
}

/// 名稱相似度：共同的字，尺寸數字不算
fn alike(a: &str, b: &str) -> f32 {
    let f = |s: &str| -> HashSet<String> { tokens(s).into_iter().filter(|t| t.parse::<u32>().map_or(t != "x", |n| n < 100)).collect() };
    let (a, b) = (f(a), f(b));
    a.intersection(&b).count() as f32 / a.len().max(1) as f32
}

/// 去掉每個檔名都有的字與尺寸，剩下的就是螢幕名稱
pub fn short_names(paths: &[&Path]) -> Vec<String> {
    let split = |p: &Path| -> Vec<String> {
        let s = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        s.split(|c: char| c == '_' || c == ' ' || c == '.').filter(|t| !t.is_empty() && crate::stage::pixels(t).is_none()).map(String::from).collect()
    };
    let all: Vec<Vec<String>> = paths.iter().map(|p| split(p)).collect();
    all.iter().zip(paths).map(|(t, p)| {
        let keep: Vec<&str> = t.iter().filter(|x| all.len() < 3 || all.iter().filter(|o| o.contains(x)).count() * 5 < all.len() * 4).map(|x| x.as_str()).collect();
        if keep.is_empty() { p.file_stem().unwrap_or_default().to_string_lossy().into_owned() } else { keep.join("_") }
    }).collect()
}

fn groups(pieces: &[Piece], m: &[Part]) -> Vec<Group> {
    let mut sets: Vec<(V3, f32, bool, Vec<usize>)> = vec![];
    for (i, p) in m.iter().enumerate() {
        if p.area < 0.01 { continue }
        if p.flat {
            match sets.iter_mut().find(|s| s.2) { Some(s) => s.3.push(i), None => sets.push(([0., 1., 0.], 0., true, vec![i])) }
        } else if let Some((n, d)) = p.plane {
            match sets.iter_mut().find(|s| !s.2 && dot(s.0, n) > 0.9995 && (s.1 - d).abs() < 0.08) { Some(s) => s.3.push(i), None => sets.push((n, d, false, vec![i])) }
        }
    }
    sets.into_iter().map(|(n, _, floor, parts)| {
        let (right, down) = axes(n);
        let boxes = parts.iter().map(|&i| pieces[i].vertices.chunks_exact(5).fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, q| {
            let (x, y) = (dot(at(q), right), dot(at(q), down));
            [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
        })).collect();
        Group { right, down, parts, boxes, floor }
    }).collect()
}

/// 一組零件攤平後，以 r 的方向套到 output 的外形上
fn lay(pieces: &[Piece], g: &Group, set: &[usize], r: u8, bounds: [f32; 4], shape: &[bool]) -> (f32, Vec<Vec<[f32; 2]>>, [f32; 4]) {
    let b = set.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, &k| { let c = g.boxes[k]; [b[0].min(c[0]), b[1].min(c[1]), b[2].max(c[2]), b[3].max(c[3])] });
    let rel: Vec<Vec<[f32; 2]>> = set.iter().map(|&k| pieces[g.parts[k]].vertices.chunks_exact(5).map(|q| {
        let p = [(dot(at(q), g.right) - b[0]) / (b[2] - b[0]).max(1e-4), (dot(at(q), g.down) - b[1]) / (b[3] - b[1]).max(1e-4)];
        turn_uv(p, 4 - r % 4)
    }).collect()).collect();
    let got = paint(rel.iter().flat_map(|v| v.chunks_exact(3).map(|t| [t[0], t[1], t[2]])), N);
    let score = iou(&got, shape);
    let uv = rel.into_iter().map(|v| v.into_iter().map(|p| [bounds[0] + p[0] * (bounds[2] - bounds[0]), bounds[1] + p[1] * (bounds[3] - bounds[1])]).collect()).collect();
    (score, uv, b)
}

fn uv_of(p: &Piece) -> Vec<[f32; 2]> { p.vertices.chunks_exact(5).map(|q| [q[3], q[4]]).collect() }

struct Finding<'a> { pieces: &'a [Piece], m: Vec<Part>, g: Vec<Group>, outs: &'a [Pic], names: &'a [String], shapes: Vec<(Vec<bool>, [f32; 4], Vec<bool>)> }

impl Finding<'_> {
    /// 每公尺幾像素由各候選投票決定；不同螢幕可能不同，取票數最高的幾個
    fn pitches(&self) -> Vec<f32> {
        let mut v: Vec<(f32, f32)> = vec![];
        for (o, pic) in self.outs.iter().enumerate() {
            let (whole, bounds, tight) = &self.shapes[o];
            for (i, m) in self.m.iter().enumerate() {
                if let Some([a, b]) = m.unit {
                    let (x, y) = (a / pic.w as f32, b / pic.h as f32);
                    if (x / y - 1.).abs() < 0.05 {
                        let s = iou(&paint(uv_of(&self.pieces[i]).chunks_exact(3).map(|t| [t[0], t[1], t[2]]), N), whole);
                        if s > 0.85 { v.push(((x * y).sqrt(), m.area.sqrt())) }
                    }
                }
            }
            for g in &self.g { for k in 0..g.parts.len() {
                let c = g.boxes[k];
                let (w, h) = ((bounds[2] - bounds[0]) * pic.w as f32, (bounds[3] - bounds[1]) * pic.h as f32);
                for r in 0..if g.floor { 4 } else { 1 } {
                    let (w, h) = if r % 2 == 0 { (w, h) } else { (h, w) };
                    let (x, y) = ((c[2] - c[0]) / w, (c[3] - c[1]) / h);
                    if (x / y - 1.).abs() < 0.03 && lay(self.pieces, g, &[k], r, *bounds, tight).0 > 0.93 { v.push(((x * y).sqrt(), self.m[g.parts[k]].area.sqrt() * 0.5)) }
                }
            } }
        }
        let mut out: Vec<f32> = vec![];
        for _ in 0..3 {
            let near = |p: f32| v.iter().filter(|x| (x.0 / p - 1.).abs() < 0.03).map(|x| x.1).sum::<f32>();
            let Some(p) = v.iter().map(|x| x.0).filter(|p| out.iter().all(|o: &f32| (p / o - 1.).abs() > 0.05)).max_by(|a, b| near(*a).total_cmp(&near(*b))) else { break };
            out.push(p);
        }
        out
    }

    /// 零件的貼圖座標本來就對著整張 output，或 output 的其中一格
    fn by_uv(&self, pitch: Option<f32>) -> Vec<Candidate> {
        let mut out = vec![];
        for (o, pic) in self.outs.iter().enumerate() {
            let (whole, ..) = &self.shapes[o];
            let mut tiles: HashMap<(u32, u32), Vec<(usize, Vec<bool>, f32)>> = HashMap::new();
            for (i, m) in self.m.iter().enumerate() {
                let Some([a, b]) = m.unit else { continue };
                let (x, y) = (a / pic.w as f32, b / pic.h as f32);
                let off = (x / y).ln().abs();
                let grid = paint(uv_of(&self.pieces[i]).chunks_exact(3).map(|t| [t[0], t[1], t[2]]), N);
                let named = crate::stage::pixels(&self.pieces[i].name).is_some_and(|(w, h)| w.abs_diff(pic.w) * 50 <= pic.w && h.abs_diff(pic.h) * 50 <= pic.h);
                if off < 0.16 {
                    let s = iou(&grid, whole);
                    let p = (x * y).sqrt();
                    let odd = pitch.map_or(0., |q| ((p / q).ln().abs() - 0.03).clamp(0., 0.4));
                    if s > 0.8 + off { out.push(Candidate { out: o, parts: vec![i], uv: vec![uv_of(&self.pieces[i])], score: s - off - odd + named as u8 as f32 * 0.06 + alike(&self.names[o], &self.pieces[i].name) * 0.05, place: None, order: false, pitch: p }) }
                }
                // 拼成 n×k 格
                if let Some(q) = pitch {
                    let (n, k) = (pic.w as f32 / (a / q), pic.h as f32 / (b / q));
                    let (rn, rk) = (n.round(), k.round());
                    if rn * rk >= 2. && rn * rk <= 64. && (n / rn - 1.).abs() < 0.04 && (k / rk - 1.).abs() < 0.04 { tiles.entry((rn as u32, rk as u32)).or_default().push((i, grid, (n / rn).ln().abs() + (k / rk).ln().abs())) }
                }
            }
            for ((n, k), list) in tiles {
                let cells = (n * k) as usize;
                if list.len() < cells { continue }
                let mut pairs: Vec<(f32, usize, usize)> = vec![];
                for c in 0..cells {
                    let (cx, cy) = ((c as u32 % n) as f32, (c as u32 / n) as f32);
                    let s = pic.shape([cx / n as f32, cy / k as f32, (cx + 1.) / n as f32, (cy + 1.) / k as f32], N);
                    for (j, l) in list.iter().enumerate() { pairs.push((iou(&l.1, &s) - l.2, c, j)) }
                }
                // 外形一樣時照名稱順序排
                let mut rank: Vec<usize> = (0..list.len()).collect();
                rank.sort_by_key(|&j| tokens(&self.pieces[list[j].0].name).into_iter().map(|t| format!("{t:0>8}")).collect::<Vec<_>>());
                let rank_of = |j: usize| rank.iter().position(|&x| x == j).unwrap();
                pairs.sort_by(|a, b| ((b.0 * 50.).round() as i32).cmp(&((a.0 * 50.).round() as i32)).then((rank_of(a.2), a.1).cmp(&(rank_of(b.2), b.1))));
                let (mut cell, mut used) = (vec![None; cells], HashSet::new());
                for (s, c, j) in &pairs { if cell[*c].is_none() && !used.contains(j) { cell[*c] = Some((*s, *j)); used.insert(*j); } }
                let got: Vec<(f32, usize)> = cell.into_iter().flatten().collect();
                if got.len() < cells { continue }
                let score = got.iter().map(|x| x.0).sum::<f32>() / cells as f32;
                if score < 0.85 { continue }
                let tie = pairs.iter().any(|(s, c, j)| *j != got[*c].1 && *s > got[*c].0 - 0.03);
                let parts: Vec<usize> = got.iter().map(|x| list[x.1].0).collect();
                let uv = parts.iter().enumerate().map(|(c, &i)| uv_of(&self.pieces[i]).into_iter().map(|[u, v]| [((c as u32 % n) as f32 + u) / n as f32, ((c as u32 / n) as f32 + v) / k as f32]).collect()).collect();
                out.push(Candidate { out: o, parts, uv, score: score - 0.03, place: None, order: tie, pitch: pitch.unwrap() });
            }
        }
        out
    }

    /// 把共平面（或俯視）的一群零件攤平，找外形和尺寸都符合的組合
    fn by_plane(&self, pitch: f32) -> Vec<Candidate> {
        let mut out = vec![];
        for (o, pic) in self.outs.iter().enumerate() {
            let (_, bounds, tight) = &self.shapes[o];
            let (w, h) = ((bounds[2] - bounds[0]) * pic.w as f32 * pitch, (bounds[3] - bounds[1]) * pic.h as f32 * pitch);
            for g in &self.g {
                let mut seen: HashSet<(u8, Vec<usize>)> = HashSet::new();
                for r in 0..if g.floor { 4u8 } else { 1 } {
                    let (w, h) = if r % 2 == 0 { (w, h) } else { (h, w) };
                    let (tw, th) = (w * 0.07 + 0.02, h * 0.07 + 0.02);
                    let fits = |b: &[f32; 4]| b[2] - b[0] <= w + tw && b[3] - b[1] <= h + th;
                    for a in g.boxes.iter().filter(|b| fits(b)) { for c in g.boxes.iter().filter(|b| fits(b)) {
                        let (x, y) = (a[0], c[1]);
                        if a[1] < y - th || c[0] < x - tw || a[3] > y + h + th || c[2] > x + w + tw { continue }
                        let inside = |b: &[f32; 4]| b[0] >= x - tw * 0.1 - 0.02 && b[1] >= y - th * 0.1 - 0.02 && b[2] <= x + w + tw && b[3] <= y + h + th;
                        let mut set: Vec<usize> = (0..g.parts.len()).filter(|&k| inside(&g.boxes[k])).collect();
                        // 落在外形外面的不算（例如隔壁螢幕的一角）
                        set.retain(|&k| {
                            let v = &self.pieces[g.parts[k]].vertices;
                            let (mut hit, mut all) = (0, 0);
                            for t in v.chunks_exact(15) {
                                let m = [0, 1, 2].map(|i| (t[i] + t[i + 5] + t[i + 10]) / 3.);
                                let p = turn_uv([(dot(m, g.right) - x) / w, (dot(m, g.down) - y) / h], 4 - r);
                                let q = p.map(|z| ((z * N as f32) as isize).clamp(0, N as isize - 1) as usize);
                                all += 1;
                                hit += tight[q[1] * N + q[0]] as usize;
                            }
                            hit * 10 >= all * 7
                        });
                        if set.is_empty() { continue }
                        let b = set.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, &k| { let c = g.boxes[k]; [b[0].min(c[0]), b[1].min(c[1]), b[2].max(c[2]), b[3].max(c[3])] });
                        let (ex, ey) = (((b[2] - b[0]) / w).ln().abs(), ((b[3] - b[1]) / h).ln().abs());
                        if ex > 0.07 || ey > 0.07 || !seen.insert((r, set.clone())) { continue }
                        let set = self.dedupe(g, set);
                        let (s, uv, b) = lay(self.pieces, g, &set, r, *bounds, tight);
                        if s < 0.8 { continue }
                        let parts: Vec<usize> = set.iter().map(|&k| g.parts[k]).collect();
                        let name = parts.iter().map(|&i| alike(&self.names[o], &self.pieces[i].name)).fold(0., f32::max);
                        out.push(Candidate { out: o, parts, uv, score: s - (ex + ey) * 0.5 + name * 0.05, place: g.floor.then_some((r, (b[0] + b[2]) / 2., (b[1] + b[3]) / 2.)), order: false, pitch });
                    } }
                }
            }
        }
        out
    }

    /// 同一塊地方有「整合版」和「分開版」時，留分開版，機關才能各自動
    fn dedupe(&self, g: &Group, mut set: Vec<usize>) -> Vec<usize> {
        set.sort_by(|a, b| self.m[g.parts[*b]].area.total_cmp(&self.m[g.parts[*a]].area));
        let mut i = 0;
        while i < set.len() && set.len() > 1 {
            let b = g.boxes[set[i]];
            let tri = |k: usize| self.pieces[g.parts[k]].vertices.chunks_exact(15).map(|t| [0, 5, 10].map(|j| [(dot(at(&t[j..]), g.right) - b[0]) / (b[2] - b[0]).max(1e-4), (dot(at(&t[j..]), g.down) - b[1]) / (b[3] - b[1]).max(1e-4)])).collect::<Vec<_>>();
            let me = paint(tri(set[i]).into_iter(), N);
            let rest = paint(set.iter().enumerate().filter(|x| x.0 != i).flat_map(|x| tri(*x.1)), N);
            let (hit, all) = me.iter().zip(&rest).fold((0, 0), |s, (a, b)| (s.0 + (*a && *b) as usize, s.1 + *a as usize));
            if hit * 100 >= all * 92 { set.remove(i); } else { i += 1 }
        }
        set.sort();
        set
    }
}

/// 依共用頂點拆成不相連的幾塊
fn split(p: &Piece) -> Vec<Piece> {
    let tri: Vec<&[f32]> = p.vertices.chunks_exact(15).collect();
    let mut root: Vec<usize> = (0..tri.len()).collect();
    fn top(r: &mut [usize], mut i: usize) -> usize { while r[i] != i { r[i] = r[r[i]]; i = r[i] } i }
    let mut first: HashMap<[i32; 3], usize> = HashMap::new();
    for (i, t) in tri.iter().enumerate() { for q in t.chunks_exact(5) {
        let k = at(q).map(|x| (x * 50.).round() as i32);
        let j = *first.entry(k).or_insert(i);
        let (a, b) = (top(&mut root, i), top(&mut root, j));
        root[a] = b;
    } }
    let mut by: BTreeMap<usize, Vec<f32>> = BTreeMap::new();
    for (i, t) in tri.iter().enumerate() { let r = top(&mut root, i); by.entry(r).or_default().extend(*t) }
    if by.len() < 2 || by.len() > 64 { return vec![p.clone()] }
    by.into_values().enumerate().map(|(i, vertices)| Piece { name: format!("{} #{}", p.name, i + 1), vertices, ..p.clone() }).collect()
}

/// 讓三角形的正面，是看起來沒有左右顛倒的那一面
pub fn face(v: &mut [f32]) {
    for t in v.chunks_exact_mut(15) {
        if (t[8] - t[3]) * (t[14] - t[4]) - (t[9] - t[4]) * (t[13] - t[3]) > 0. { for k in 0..5 { t.swap(5 + k, 10 + k) } }
    }
}

/// 圖上離 x 最近的直線（跨過 y0..y1 大半高度的顏色分界）；連在一起的線（含框線）算同一條，取中間
fn line(o: &Pic, x: f32, y0: usize, y1: usize, reach: isize) -> Option<f32> {
    let strong = |x: isize| x > 1 && x + 1 < o.gw as isize && (y0..y1).filter(|y| {
        let (a, b) = ((y * o.gw + x as usize - 2), (y * o.gw + x as usize + 1));
        o.mask[a] != o.mask[b] || (0..3).any(|k| o.rgba[a * 4 + k].abs_diff(o.rgba[b * 4 + k]) > 24)
    }).count() * 10 > (y1 - y0) * 8;
    let mut lines: Vec<(isize, isize)> = vec![];
    for h in (x as isize - reach..=x as isize + reach).filter(|x| strong(*x)) { match lines.last_mut() { Some(l) if h - l.1 < 12 => l.1 = h, _ => lines.push((h, h)) } }
    lines.iter().map(|l| (l.0 + l.1) as f32 / 2.).min_by(|a, b| (a - x).abs().total_cmp(&(b - x).abs()))
}

/// 橫向的分界線，用來對準每一排的下緣
fn floor_line(o: &Pic, y: f32, x0: usize, x1: usize) -> Option<usize> {
    let reach = (o.gh as f32 * 0.03) as isize;
    let strong = |y: isize| y > 1 && y + 1 < o.gh as isize && (x0..x1).filter(|x| {
        let (a, b) = ((y as usize - 2) * o.gw + x, (y as usize + 1) * o.gw + x);
        o.mask[a] != o.mask[b] || (0..3).any(|k| o.rgba[a * 4 + k].abs_diff(o.rgba[b * 4 + k]) > 24)
    }).count() * 10 > (x1 - x0) * 8;
    let mut lines: Vec<(isize, isize)> = vec![];
    for h in (y as isize - reach..=y as isize + reach).filter(|y| strong(*y)) { match lines.last_mut() { Some(l) if h - l.1 < 12 => l.1 = h, _ => lines.push((h, h)) } }
    lines.iter().map(|l| (l.0 + l.1) as f32 / 2.).min_by(|a, b| (a - y).abs().total_cmp(&(b - y).abs())).map(|y| y.round() as usize)
}

/// 立面的左右分界，移到圖上真正的分界線（模型的比例常和最後的像素圖差一點）
fn snap(p: &mut Piece, o: &Pic) {
    let key = |x: f32| (x * 4096.).round() as i32;
    let mut edges: BTreeMap<i32, (f32, f32)> = BTreeMap::new();
    for t in p.vertices.chunks_exact(15) {
        let n = norm(cross(sub(at(&t[5..]), at(t)), sub(at(&t[10..]), at(t))));
        if n[1].abs() > 0.2 { return }
        for (a, b) in [(0, 5), (5, 10), (10, 0)] {
            let (u, w, v0, v1) = (t[a + 3], t[b + 3], t[a + 4].min(t[b + 4]), t[a + 4].max(t[b + 4]));
            if key(u) == key(w) && v1 - v0 > 1e-3 { let e = edges.entry(key(u)).or_insert((v0, v1)); *e = (e.0.min(v0), e.1.max(v1)) }
        }
    }
    let ks: Vec<i32> = edges.keys().copied().collect();
    if ks.len() < 3 { return }
    let mut to: Vec<f32> = ks.iter().map(|k| *k as f32 / 4096.).collect();
    let reach = (o.gw as f32 * 0.025) as isize;
    for i in 1..ks.len() - 1 {
        let (v0, v1) = edges[&ks[i]];
        let m = (v1 - v0) * 0.15;
        let (y0, y1) = (((v0 + m) * o.gh as f32) as usize, (((v1 - m) * o.gh as f32) as usize).min(o.gh));
        if y1 < y0 + 2 { continue }
        let x = to[i] * o.gw as f32;
        if let Some(b) = line(o, x, y0, y1, reach) { to[i] = b / o.gw as f32 }
    }
    if to.windows(2).any(|w| w[1] <= w[0]) { return }
    for q in p.vertices.chunks_exact_mut(5) {
        let k = q[3] * 4096.;
        let i = ks.partition_point(|x| (*x as f32) < k).clamp(1, ks.len() - 1);
        q[3] = to[i - 1] + (k - ks[i - 1] as f32) / (ks[i] - ks[i - 1]) as f32 * (to[i] - to[i - 1]);
    }
}

/// 依台面分機關：每塊水平的零件一座，貼著它邊緣往下的立面一起動。跨好幾座的立面會拆開。回傳新增幾座
pub fn lifts(s: &mut Stage) -> usize {
    let normal = |t: &[f32]| norm(cross(sub(at(&t[5..]), at(t)), sub(at(&t[10..]), at(t))));
    struct Deck { piece: usize, top: f32, tri: Vec<[[f32; 2]; 3]> }
    let decks: Vec<Deck> = s.pieces.iter().enumerate().filter(|(_, p)| p.screen >= 0 && p.lift < 0 && p.size.is_none() && !p.vertices.is_empty() && p.vertices.chunks_exact(15).all(|t| normal(t)[1].abs() > 0.99 || normal(t) == [0.; 3]))
        .map(|(i, p)| Deck { piece: i, top: p.vertices[1], tri: p.vertices.chunks_exact(15).map(|t| [0, 5, 10].map(|k| [t[k], t[k + 2]])).collect() }).collect();
    let inside = |d: &Deck, x: f32, z: f32| d.tri.iter().any(|t| {
        let e = |a: [f32; 2], b: [f32; 2]| (b[0] - a[0]) * (z - a[1]) - (b[1] - a[1]) * (x - a[0]);
        let v = [e(t[0], t[1]), e(t[1], t[2]), e(t[2], t[0])];
        v.iter().all(|x| *x >= 0.) || v.iter().all(|x| *x <= 0.)
    });
    let first = s.lifts.len();
    for d in &decks {
        let p = &s.pieces[d.piece];
        let group = s.screens[p.screen as usize].name.clone();
        let mut name = p.name.clone();
        let mut i = 2;
        while s.lifts.iter().any(|l| l.name == name) { name = format!("{} {i}", p.name); i += 1 }
        s.lifts.push(crate::stage::Lift { name, group, min: 0., max: 2., kind: crate::stage::Move::Up, body: true });
    }
    for (k, d) in decks.iter().enumerate() { s.pieces[d.piece].lift = (first + k) as i32 }
    let mut out = vec![];
    for p in std::mem::take(&mut s.pieces) {
        if p.screen < 0 || p.lift >= 0 || p.size.is_some() { out.push(p); continue }
        // 立面的正面朝外，往回退一點就會落在它所屬的台面上
        let owner = |t: &[f32]| -> i32 {
            let n = normal(t);
            if n[1].abs() > 0.2 { return -1 }
            let c = [0, 1, 2].map(|k| (t[k] + t[k + 5] + t[k + 10]) / 3. - n[k] * 0.12);
            let top = t[1].max(t[6]).max(t[11]);
            decks.iter().position(|d| (d.top - top).abs() < 0.06 && inside(d, c[0], c[2])).map_or(-1, |k| (first + k) as i32)
        };
        let mut by: BTreeMap<i32, Vec<f32>> = BTreeMap::new();
        for t in p.vertices.chunks_exact(15) { by.entry(owner(t)).or_default().extend(t) }
        let many = by.len() > 1;
        for (l, vertices) in by { out.push(Piece { name: if many && l >= 0 { format!("{}（{}）", p.name, s.lifts[l as usize].name) } else { p.name.clone() }, lift: l, vertices, ..p.clone() }) }
    }
    s.pieces = out;
    decks.len()
}

/// 立面的一片：從外面看，左緣與右緣
struct Face { piece: usize, tri: Vec<usize>, n: V3, right: V3, left: V3, end: V3, w: f32, h: f32, top: f32 }

/// 把直立的零件拆成一片一片平面
fn faces(pieces: &[Option<Piece>]) -> Vec<Face> {
    let mut out = vec![];
    for (i, p) in pieces.iter().enumerate() {
        let Some(p) = p else { continue };
        let v = &p.vertices;
        let mid = v.chunks_exact(5).fold([0f32; 3], |a, q| [a[0] + q[0], a[1] + q[1], a[2] + q[2]]).map(|x| x / (v.len() / 5) as f32);
        let mut sets: Vec<(V3, Vec<usize>, Vec<V3>)> = vec![];
        for (k, t) in v.chunks_exact(15).enumerate() {
            let q = [at(t), at(&t[5..]), at(&t[10..])];
            let mut n = norm(cross(sub(q[1], q[0]), sub(q[2], q[0])));
            if n == [0.; 3] || n[1].abs() > 0.2 { continue }
            // 朝外：離開零件中心的那一面
            if dot(n, sub(q[0], mid)) < 0. { n = n.map(|x| -x) }
            let hit = sets.iter_mut().find(|s| dot(s.0, n) > 0.999 && dot(sub(q[0], s.2[0]), n).abs() < 0.03 && q.iter().any(|a| s.2.iter().any(|b| { let d = sub(*a, *b); dot(d, d) < 4e-4 })));
            match hit { Some(s) => { s.1.push(k); s.2.extend(q) } None => sets.push((n, vec![k], q.to_vec())) }
        }
        for (n, tri, pts) in sets {
            let right = norm(cross([0., 1., 0.], n));
            let lim = |a: V3| pts.iter().fold((f32::MAX, f32::MIN), |s, q| (s.0.min(dot(*q, a)), s.1.max(dot(*q, a))));
            let ((x0, x1), (y0, y1)) = (lim(right), lim([0., 1., 0.]));
            if x1 - x0 < 0.05 || y1 - y0 < 0.05 { continue }
            let d = dot(pts[0], n);
            let on = |x: f32| [0, 1, 2].map(|k| right[k] * x + n[k] * d);
            out.push(Face { piece: i, tri, n, right, left: on(x0), end: on(x1), w: x1 - x0, h: y1 - y0, top: y1 });
        }
    }
    out
}

/// 立面圖的排列和模型貼圖不同時：從外面看，牆面由左到右的順序就是圖上由左到右的順序。
/// 依寬度與圖上的分界線，把相鄰的牆面一排一排放進去。回傳 (第幾片, 圖上的範圍)
fn walls(o: &Pic, f: &[Face], pitch: f32) -> Option<Vec<(usize, [f32; 4])>> {
    let s = o.gw as f32 / o.w as f32; // 公尺 -> 格
    let m = s / pitch;
    // 相鄰的牆面接成一串
    let next: Vec<Vec<usize>> = f.iter().enumerate().map(|(i, a)| (0..f.len()).filter(|&j| {
        let (b, d) = (&f[j], sub(a.end, f[j].left));
        i != j && (d[0].hypot(d[2])) < 0.35 && (a.h / b.h - 1.).abs() < 0.06 && (a.top - b.top).abs() < 0.3 && dot(a.n, b.n) > 0.2
    }).collect()).collect();
    let mut runs: Vec<Vec<usize>> = vec![];
    for i in 0..f.len() {
        let mut todo = vec![vec![i]];
        while let Some(r) = todo.pop() {
            for &j in &next[*r.last().unwrap()] { if !r.contains(&j) && r.len() < 40 && runs.len() < 20_000 { let mut q = r.clone(); q.push(j); todo.push(q) } }
            runs.push(r);
        }
    }
    let px = |x: usize, y: usize| { let i = (y.min(o.gh - 1) * o.gw + x.min(o.gw - 1)) * 4; [o.rgba[i] as i32, o.rgba[i + 1] as i32, o.rgba[i + 2] as i32] };
    let differ = |a: [i32; 3], b: [i32; 3]| (0..3).map(|k| (a[k] - b[k]).abs()).max().unwrap() > 18;
    // 直線兩側（跳過框線）顏色不同的比例
    let side = |x: f32, y0: usize, y1: usize| {
        let (x, n) = (x as isize, (y1 - y0).max(1));
        (y0..y1).filter(|&y| differ(px((x - 12).max(0) as usize, y), px((x + 12) as usize, y)) || (-4..4).any(|d| differ(px((x + d).max(0) as usize, y), px((x + d + 3).max(0) as usize, y)))).count() as f32 / n as f32
    };
    let mut free = o.mask.clone();
    let total = free.iter().filter(|x| **x).count();
    let (mut used, mut out): (HashSet<usize>, Vec<(usize, [f32; 4])>) = (HashSet::new(), vec![]);
    for y in 0..o.gh {
        loop {
            let row = &free[y * o.gw..(y + 1) * o.gw];
            let Some(x0) = row.iter().position(|x| *x) else { break };
            let x1 = x0 + row[x0..].iter().take_while(|x| **x).count();
            let wide = (x1 - x0) as f32;
            if wide < 6. { free[y * o.gw + x0..y * o.gw + x1].fill(false); continue }
            let mut best: Option<(f32, &Vec<usize>, usize)> = None;
            for r in runs.iter().filter(|r| r.iter().all(|i| !used.contains(i))) {
                let w: f32 = r.iter().map(|&i| f[i].w * m).sum();
                let off = (w / wide).ln().abs();
                if off > 0.06 { continue }
                let y1 = (y as f32 + f[r[0]].h * m).round().min(o.gh as f32) as usize;
                let y1 = if o.gh - y1 < 14 { o.gh } else { floor_line(o, y1 as f32, x0, x1).unwrap_or(y1) };
                let (a, b) = ((x0 + 3).min(x1), x1.saturating_sub(3).max(x0 + 3));
                let full = (y..y1).map(|v| free[v * o.gw + a..v * o.gw + b].iter().filter(|z| **z).count()).sum::<usize>() as f32 / ((y1 - y).max(1) * (b - a).max(1)) as f32;
                if full < 0.93 { continue }
                let mut x = x0 as f32;
                let cut: f32 = r[..r.len() - 1].iter().map(|&i| { x += f[i].w * m * wide / w; side(x, y, y1) }).sum::<f32>() / (r.len() - 1).max(1) as f32;
                let score = full - off * 4. + if r.len() > 1 { cut - 0.5 } else { 0. };
                if best.as_ref().is_none_or(|b| score > b.0) { best = Some((score, r, y1)) }
            }
            let Some((_, r, y1)) = best else { free[y * o.gw + x0..y * o.gw + x1].fill(false); continue };
            let w: f32 = r.iter().map(|&i| f[i].w).sum();
            let mut x = x0 as f32;
            let (mut plan, h) = (x0 as f32, y1 - y);
            for (n, &i) in r.iter().enumerate() {
                plan += f[i].w / w * wide;
                let e = if n + 1 == r.len() { x1 as f32 } else { line(o, plan, y + h / 6, (y1 - h / 6).max(y + h / 6 + 1), (o.gw as f32 * 0.025) as isize).filter(|e| *e > x + 2.).unwrap_or(plan) };
                out.push((i, [x / o.gw as f32, y as f32 / o.gh as f32, e / o.gw as f32, y1 as f32 / o.gh as f32]));
                x = e;
                used.insert(i);
            }
            for v in y..y1.min(o.gh) { free[v * o.gw + x0..v * o.gw + x1].fill(false) }
        }
    }
    let got: f32 = out.iter().map(|x| (x.1[2] - x.1[0]) * (x.1[3] - x.1[1])).sum::<f32>() * (o.gw * o.gh) as f32;
    (out.len() > 1 && got > total as f32 * 0.85).then_some(out)
}

fn named(p: &Pic) -> bool {
    let s = p.path.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    ["input", "全圖", "全图", "總圖", "总图", "展開圖"].iter().any(|k| s.contains(k))
}

/// 讀圖並分出 input：面積最大、而且裡面找得到其他圖的那張
pub fn read(paths: &[PathBuf], step: &dyn Fn(String)) -> Res<(Option<Pic>, Vec<Pic>)> {
    let mut all = vec![];
    for (i, p) in paths.iter().enumerate() {
        step(format!("讀取圖片 {}／{}", i + 1, paths.len()));
        all.push(Pic::load(p, 2048)?);
    }
    let big = (0..all.len()).max_by_key(|&i| (named(&all[i]), all[i].w as u64 * all[i].h as u64));
    let Some(b) = big.filter(|_| all.len() > 1) else { return Ok((None, all)) };
    let rest: u64 = all.iter().enumerate().filter(|x| x.0 != b).map(|x| x.1.w as u64 * x.1.h as u64).max().unwrap_or(0);
    // 沒有明顯比其他大，也沒寫 input，就當作全部都是 output
    if !named(&all[b]) && (all[b].w as u64 * all[b].h as u64) < rest * 6 / 5 { return Ok((None, all)) }
    let input = all.remove(b);
    Ok((Some(input), all))
}

pub fn run(name: &str, fps: f64, pieces: Vec<Piece>, images: &[PathBuf], book: &Manual, step: &dyn Fn(String)) -> Res<Outcome> {
    let fps = book.fps.unwrap_or(fps);
    let (input, outs) = read(images, step)?;
    if outs.is_empty() { return Err("沒有 output 圖".into()) }
    let (mut input, mut outs) = (input, outs);
    let (mut k, mut spots) = (1., vec![None; outs.len()]);
    // 一張 output 裡塞了好幾面屏：整張拿去 input 裡找不到，要切開才找得到。
    // 每張都是同樣大小的畫布時多半是這種，先切開試；不然先整張找，找不到再切
    let mut cells = if pieces.is_empty() { vec![] } else { crate::canvas::cells(&outs) };
    let many = |i: usize| cells.iter().filter(|c| c.0 == i).count() > 1;
    let canvas = outs.iter().all(|o| (o.w, o.h) == (outs[0].w, outs[0].h));
    if (0..outs.len()).filter(|&i| many(i)).count() * 2 < outs.len() || (!canvas && input.is_none()) { cells.clear() }
    let whole = |step: &dyn Fn(String)| { step("在 input 裡找每張 output 的位置".into()); locate(input.as_ref().unwrap(), &outs) };
    let mut inside = vec![None; cells.len()];
    if input.is_some() && (cells.is_empty() || !canvas) { (k, spots) = whole(step); if spots.iter().flatten().count() * 2 > outs.len() { cells.clear() } }
    if let Some(i) = input.as_ref().filter(|_| !cells.is_empty()) {
        step("在 input 裡找每面屏的位置".into());
        inside = crate::canvas::spots(i, &outs, &cells);
        if inside.iter().flatten().count() * 2 < cells.len() { cells.clear(); if canvas { (k, spots) = whole(step) } }
    }
    // 檔名沒寫 input，裡面又找不到其他圖：它其實是最大的那張 output
    if input.as_ref().is_some_and(|i| cells.is_empty() && !named(i)) && spots.iter().flatten().count() * 2 < outs.len() { outs.push(input.take().unwrap()); spots = vec![None; outs.len()]; k = 1. }
    let names = short_names(&outs.iter().map(|o| o.path.as_path()).collect::<Vec<_>>());
    step("比對模型".into());
    let mut stage = Stage { name: name.into(), fps, ..Default::default() };
    for (o, n) in outs.iter().zip(&names) {
        let tidy = n.to_lowercase();
        let mut aliases = vec![tidy.clone()];
        let joined: String = tidy.chars().filter(|c| c.is_alphanumeric()).collect();
        if joined != tidy { aliases.push(joined) }
        stage.screens.push(Screen { id: n.clone(), name: n.clone(), width: o.w, height: o.h, aliases, ..Default::default() });
    }
    if !cells.is_empty() {
        let mut r = crate::canvas::run(stage, pieces, inside, outs, cells, book, step)?;
        // 說明書寫的整張尺寸和 input 比例不同，代表兩份資料不是同一版
        if let Some(i) = &input {
            let shape = |w: u32, h: u32| w as f32 / h as f32;
            let big: Vec<_> = book.sizes.iter().filter(|s| s.0 as u64 * s.1 as u64 > 2 * 3840 * 2160 && s.0 > 4096).collect();
            if !big.is_empty() && !big.iter().any(|s| (shape(s.0, s.1) / shape(i.w, i.h) - 1.).abs() < 0.02) { r.note += &format!("。注意：說明書的整張尺寸是 {}，和這張 input 的比例不同，可能不是同一版", big.iter().map(|s| format!("{}×{}", s.0, s.1)).collect::<Vec<_>>().join("、")) }
        }
        return Ok(r)
    }
    if pieces.is_empty() { return Ok(flat(stage, &outs, &spots, input.is_some())) }

    let m: Vec<Part> = pieces.iter().map(measure).collect();
    let g = groups(&pieces, &m);
    let shapes = outs.iter().map(|o| { let b = o.bounds(); (o.shape([0., 0., 1., 1.], N), b, o.shape(b, N)) }).collect();
    let f = Finding { pieces: &pieces, m, g, outs: &outs, names: &names, shapes };
    let pitches = f.pitches();
    let mut all = f.by_uv(pitches.first().copied());
    let planes: Vec<Vec<Candidate>> = std::thread::scope(|s| pitches.iter().map(|&p| { let f = &f; s.spawn(move || f.by_plane(p)) }).collect::<Vec<_>>().into_iter().map(|h| h.join().unwrap()).collect());
    all.extend(planes.into_iter().flatten());

    // input 的平面配置與俯視舞台一致時，用它分辨外形相同的螢幕
    let link = |c: &Candidate| -> Option<(u8, f32, f32)> {
        let ((r, x, y), s) = (c.place?, spots[c.out]?);
        let turn = (r + 4 - s.turn) % 4;
        let (mut a, mut b) = (s.x + s.w / 2., s.y + s.h / 2.);
        for _ in 0..turn { (a, b) = (-b, a) }
        Some((turn, x / c.pitch - a, y / c.pitch - b))
    };
    let agree = |a: (u8, f32, f32), b: (u8, f32, f32)| a.0 == b.0 && (a.1 - b.1).hypot(a.2 - b.2) < 260.;
    let mut best: Option<((u8, f32, f32), usize, f32)> = None;
    for c in &all {
        let Some(t) = link(c) else { continue };
        let mut per: HashMap<usize, f32> = HashMap::new();
        for d in &all { if link(d).is_some_and(|u| agree(t, u)) { let e = per.entry(d.out).or_default(); *e = e.max(d.score) } }
        let s: f32 = per.values().sum();
        if per.len() >= 2 && best.is_none_or(|b| s > b.2 + 1e-4) { best = Some((t, per.len(), s)) }
    }
    let mut placed: HashSet<usize> = HashSet::new();
    if let Some((t, ..)) = best {
        for c in &mut all { if let Some(u) = link(c) { if agree(t, u) { c.score += 0.5; placed.insert(c.out); } else { c.score -= 0.3 } } }
    }

    all.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut chosen: Vec<Option<(Candidate, bool)>> = vec![None; outs.len()];
    let mut used: HashSet<usize> = HashSet::new();
    for i in 0..all.len() {
        let c = &all[i];
        if chosen[c.out].is_some() || c.parts.iter().any(|p| used.contains(p)) { continue }
        // 還有幾乎一樣好的別種對法
        let twin = all.iter().any(|d| d.out == c.out && d.score > c.score - 0.03 && !d.parts.iter().any(|p| used.contains(p)) && (d.place.map(|p| p.0) != c.place.map(|p| p.0) || !d.parts.iter().any(|p| c.parts.contains(p))));
        used.extend(&c.parts);
        chosen[c.out] = Some((c.clone(), twin));
    }

    let mut found = vec![];
    let mut old: Vec<Option<Piece>> = pieces.iter().cloned().map(Some).collect();
    for (o, c) in chosen.iter().enumerate() {
        let Some((c, twin)) = c else {
            // 立面圖：留到最後，用剩下的牆面推算
            found.push(Found { screen: o, sure: Sure::No, text: "模型裡找不到對應的面".into() });
            continue
        };
        for (&i, uv) in c.parts.iter().zip(&c.uv) {
            let mut p = old[i].take().unwrap();
            for (q, t) in p.vertices.chunks_exact_mut(5).zip(uv) { q[3] = t[0]; q[4] = t[1] }
            p.screen = o as i32;
            p.mapped = true;
            face(&mut p.vertices);
            // 一個零件包含好幾座台的立面時拆開，才能分別設定機關
            if f.m[i].plane.is_none() { stage.pieces.extend(split(&p)) } else { stage.pieces.push(p) }
        }
        let shape = if placed.contains(&o) { c.score - 0.5 } else { c.score };
        let (sure, text) = if c.order { (Sure::Check, "外形相同，照零件名稱順序排，請確認順序") }
            else if *twin { (Sure::Check, "有其他位置或方向也符合，請確認") }
            else if shape < 0.9 { (Sure::Check, "外形不完全相同，請確認") }
            else { (Sure::Yes, "") };
        found.push(Found { screen: o, sure, text: text.into() });
    }
    // 沒用到、而且和已對上的零件重疊的（同一塊的整合版），拿掉
    let key = |q: &[f32]| at(q).map(|x| (x * 25.).round() as i32);
    let near: HashSet<[i32; 3]> = stage.pieces.iter().flat_map(|p| p.vertices.chunks_exact(5)).flat_map(|q| { let k = key(q); (0..27).map(move |i| [k[0] + i % 3 - 1, k[1] + i / 3 % 3 - 1, k[2] + i / 9 - 1]) }).collect();
    let mut gone = 0;
    for p in &mut old { if p.as_ref().is_some_and(|p| p.vertices.chunks_exact(5).all(|q| near.contains(&key(q)))) { *p = None; gone += 1 } }
    if let Some(&pitch) = pitches.first() {
        for (o, pic) in f.outs.iter().enumerate() {
            if chosen[o].is_some() { continue }
            // 分開的零件優先；整合版的牆面和它們重疊，不能一起算
            let mut seen: HashSet<[i32; 3]> = HashSet::new();
            let mut order: Vec<usize> = (0..old.len()).filter(|&i| old[i].is_some()).collect();
            order.sort_by_key(|&i| old[i].as_ref().unwrap().vertices.len());
            let mut own: Vec<Option<Piece>> = vec![None; old.len()];
            for i in order {
                let p = old[i].as_ref().unwrap();
                let c: Vec<[i32; 3]> = p.vertices.chunks_exact(15).map(|t| [0, 1, 2].map(|k| ((t[k] + t[k + 5] + t[k + 10]) / 3. * 20.).round() as i32)).collect();
                if c.iter().filter(|x| seen.contains(*x)).count() * 2 > c.len() { continue }
                seen.extend(c);
                own[i] = Some(p.clone());
            }
            let list = faces(&own);
            let Some(got) = walls(pic, &list, pitch) else { continue };
            let mut taken: HashMap<usize, HashSet<usize>> = HashMap::new();
            for (k, r) in got {
                let a = &list[k];
                let p = old[a.piece].as_ref().unwrap();
                let x0 = dot(a.left, a.right);
                let mut v = vec![];
                for &t in &a.tri { for q in p.vertices[t * 15..t * 15 + 15].chunks_exact(5) {
                    let (x, y) = ((dot(at(q), a.right) - x0) / a.w, (a.top - q[1]) / a.h);
                    v.extend([q[0], q[1], q[2], r[0] + x * (r[2] - r[0]), r[1] + y * (r[3] - r[1])]);
                } }
                taken.entry(a.piece).or_default().extend(&a.tri);
                face(&mut v);
                stage.pieces.push(Piece { name: format!("{} #{}", p.name, k + 1), screen: o as i32, mapped: true, vertices: v, ..Default::default() });
            }
            for (i, t) in taken {
                let p = old[i].as_mut().unwrap();
                p.vertices = p.vertices.chunks_exact(15).enumerate().filter(|x| !t.contains(&x.0)).flat_map(|x| x.1.iter().copied()).collect();
                if p.vertices.is_empty() { old[i] = None }
            }
            found[o] = Found { screen: o, sure: Sure::Check, text: "依牆面順序推算，請確認左右與先後".into() };
        }
    }
    // 整合版裡已經用到的部分，整個拿掉
    let near: HashSet<[i32; 3]> = stage.pieces.iter().flat_map(|p| p.vertices.chunks_exact(5)).map(|q| key(q)).collect();
    for p in old.into_iter().flatten() {
        let n = p.vertices.len() / 5;
        if n > 30 && p.vertices.chunks_exact(5).filter(|q| near.contains(&key(q))).count() * 4 > n * 3 { gone += 1 } else { stage.pieces.push(p) }
    }
    for p in &mut stage.pieces { if p.screen >= 0 { snap(p, &f.outs[p.screen as usize]) } }
    let ok = found.iter().filter(|f| f.sure == Sure::Yes).count();
    let mut note = format!("{} 張 output：{ok} 張自動對好", outs.len());
    let (check, no) = (found.iter().filter(|f| f.sure == Sure::Check).count(), found.iter().filter(|f| f.sure == Sure::No).count());
    if check > 0 { note += &format!("，{check} 張請確認") }
    if no > 0 { note += &format!("，{no} 張要手動指定") }
    if input.is_some() { note += &format!("。input 裡找到 {} 張", spots.iter().flatten().count()); if (k - 1.).abs() > 0.01 { note += &format!("（input 是 {:.0}% 縮圖）", k * 100.) } }
    if gone > 0 { note += &format!("。略過 {gone} 個重複的零件") }
    if std::env::var_os("HAP_AUTO_LOG").is_some() {
        eprintln!("pitch {pitches:?} k {k} link {best:?}");
        for (o, n) in names.iter().enumerate() {
            eprintln!("{n}: spot {:?}", spots[o]);
            for c in all.iter().filter(|c| c.out == o).take(4) { eprintln!("   {:.3} {:?} {:?}", c.score, c.place, c.parts.iter().map(|&i| pieces[i].name.as_str()).collect::<Vec<_>>()) }
        }
    }
    let guides = outs.into_iter().map(guide).collect();
    Ok(Outcome { stage, found, guides, note })
}

/// 參考圖：螢幕以外的部分塗黑
pub fn guide(o: Pic) -> (u32, u32, Vec<u8>) {
    let mut d = o.rgba;
    for (p, m) in d.chunks_exact_mut(4).zip(&o.mask) { if !m { p[..3].fill(0) } p[3] = 255 }
    (o.gw as u32, o.gh as u32, d)
}

/// 沒有模型：照 input 的位置平排成一面牆；沒有 input 就排成一列
fn flat(mut stage: Stage, outs: &[Pic], spots: &[Option<Spot>], input: bool) -> Outcome {
    const M: f32 = 0.0039; // 一般 P3.9 屏
    let bottom = spots.iter().flatten().map(|s| s.y + s.h).fold(0., f32::max);
    let mut x = spots.iter().flatten().map(|s| s.x + s.w).fold(0., f32::max) + if input { 300. } else { 0. };
    let mut found = vec![];
    for (i, o) in outs.iter().enumerate() {
        let s = spots[i].unwrap_or_else(|| { let s = Spot { turn: 0, x, y: bottom - o.h as f32, w: o.w as f32, h: o.h as f32, score: 0. }; x += o.w as f32 + 300.; s });
        let mut v = vec![];
        for (a, b) in [(0., 0.), (0., 1.), (1., 1.), (0., 0.), (1., 1.), (1., 0.)] {
            let t = turn_uv([a, b], 4 - s.turn);
            v.extend([(s.x + a * s.w) * M, (bottom - s.y - b * s.h) * M, 0., t[0], t[1]]);
        }
        stage.pieces.push(Piece { name: stage.screens[i].name.clone(), screen: i as i32, mapped: true, vertices: v, ..Default::default() });
        let lost = input && spots[i].is_none();
        found.push(Found { screen: i, sure: if lost { Sure::Check } else { Sure::Yes }, text: if lost { "input 裡找不到，先排在旁邊".into() } else { String::new() } });
    }
    let w = stage.pieces.iter().flat_map(|p| p.vertices.iter().step_by(5)).copied().fold(0., f32::max) / 2.;
    for p in &mut stage.pieces { for q in p.vertices.chunks_exact_mut(5) { q[0] -= w } }
    let guides = outs.iter().map(|o| guide(Pic { path: o.path.clone(), rgba: o.rgba.clone(), mask: o.mask.clone(), ..*o })).collect();
    Outcome { stage, found, guides, note: format!("沒有舞台模型，先照{}排成平面。之後拖入模型再自動設定一次即可", if input { " input 的位置" } else { "順序" }) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正面與貼圖方向都正確的四邊形；o 是左上角，r、d 是往右、往下的邊
    fn quad(o: V3, r: V3, d: V3, name: &str) -> Piece {
        let mut v = vec![];
        for (a, b) in [(0., 0.), (0., 1.), (1., 1.), (0., 0.), (1., 1.), (1., 0.)] { v.extend([0, 1, 2].map(|k| o[k] + r[k] * a + d[k] * b)); v.extend([a, b]) }
        Piece { name: name.into(), mapped: true, vertices: v, ..Default::default() }
    }

    fn picture(dir: &Path, name: &str, w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> PathBuf {
        let p = dir.join(name);
        image::RgbImage::from_fn(w, h, |x, y| image::Rgb(f(x, y))).save(&p).unwrap();
        p
    }

    /// 主屏、左右兩塊外形相同的地台、一塊地台的前立面；零件名稱沒有任何線索
    #[test]
    fn sets_up_a_show() {
        let dir = std::env::temp_dir().join(format!("auto-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let main = |x: u32, y: u32| if (x / 100 + y / 100) % 2 == 0 { [200, 60, 60] } else { [60, 60, 200] };
        let left = |x: u32, y: u32| if x + y < 250 { [40, 200, 90] } else { [220, 210, 40] };
        let right = |x: u32, y: u32| if y < 100 { [200, 40, 200] } else { [30, 200, 220] };
        let front = |x: u32, _: u32| [(x / 2) as u8, 120, 40];
        let files = vec![
            picture(&dir, "Show_main.png", 1000, 500, main), picture(&dir, "Show_L.png", 400, 300, left),
            picture(&dir, "Show_R.png", 400, 300, right), picture(&dir, "Show_front.png", 400, 50, front),
            picture(&dir, "Show_all.png", 1200, 1100, |x, y| match (x, y) {
                (100..1100, 0..500) => main(x - 100, y),
                (100..500, 600..900) => left(x - 100, y - 600),
                (700..1100, 600..900) => right(x - 700, y - 600),
                (100..500, 1000..1050) => front(x - 100, y - 1000),
                _ => [255; 3],
            }),
        ];
        // 每像素 1 公分
        let pieces = vec![
            quad([2., 1., 0.], [4., 0., 0.], [0., 0., 3.], "a"), quad([-4., 1., 0.], [4., 0., 0.], [0., 0., 3.], "b"),
            quad([-4., 8., -1.], [10., 0., 0.], [0., -5., 0.], "c"), quad([-4., 1., 3.], [4., 0., 0.], [0., -0.5, 0.], "d"),
        ];
        let mut r = run("t", 30., pieces, &files, &Manual::default(), &|_| {}).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let of = |s: &Stage, n: &str| { let k = s.screens.iter().position(|x| x.name == n).unwrap(); s.pieces.iter().filter(|p| p.screen == k as i32).map(|p| p.name.clone()).collect::<Vec<_>>() };
        assert_eq!(r.stage.screens.len(), 4);
        assert_eq!((of(&r.stage, "main"), of(&r.stage, "L"), of(&r.stage, "R"), of(&r.stage, "front")), (vec!["c".to_string()], vec!["b".into()], vec!["a".into()], vec!["d".into()]));
        // 兩座地台各一座機關，前立面跟著左邊那座
        assert_eq!(lifts(&mut r.stage), 2);
        let lift = |n: &str| r.stage.pieces.iter().find(|p| p.name == n).unwrap().lift;
        assert_eq!((lift("d"), lift("c")), (lift("b"), -1));
    }
}
