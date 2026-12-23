//! 自動設定，一張 output 裡塞了好幾面屏的情況（例如 3840×2160 裡有主屏加升降台）。
//!
//! 1. 把 output 圖切成一面一面的屏
//! 2. 讀圖上的屏名與尺寸（ai），再查說明書裡的用途（manual）
//! 3. 牆面：模型裡最大的一片立面，由左到右依寬度分給 input 上同一排的屏
//! 4. 升降台：模型裡水平的零件，依大小與左右順序；折下去的側面補出來
//! 5. 地屏：模型沒有這一塊時，放在圓形舞台上
use crate::ai;
use crate::auto::{self, blobs, Found, Outcome, Pic, Sure};
use crate::hap::Res;
use crate::manual::{self, Manual, Role};
use crate::stage::{Lift, Move, Piece, Stage};
use crate::view::{cross, dot, norm, sub, V3};
use std::collections::HashMap;

/// 一面屏
pub struct Pane {
    pub out: usize,
    pub r: [f32; 4], // 在 output 圖上：左、上、寬、高（圖的像素）
    pub name: String,
    pub role: Option<Role>,
    pub note: String,
    fold: bool,             // 分三段，左右兩段是側面
    max: Option<f32>,
    group: Option<usize>,   // 說明書上的同一組
    spot: Option<[f32; 4]>, // 在 input 上：左、上、寬、高
}

// ---------- 切開 ----------

/// 整行同一個顏色的直行（框線、間隔）；中間 80% 裡有九成以上接近中位數才算
fn plain(o: &Pic, r: [usize; 4], i: usize, tall: bool) -> Option<[i32; 3]> {
    let n = if tall { r[3] } else { r[2] };
    let px = |k: usize| { let (x, y) = if tall { (r[0] + i, r[1] + k) } else { (r[0] + k, r[1] + i) }; let j = (y * o.gw + x) * 4; [o.rgba[j] as i32, o.rgba[j + 1] as i32, o.rgba[j + 2] as i32] };
    let v: Vec<[i32; 3]> = (n / 10..n - n / 10).map(px).collect();
    if v.len() < 8 { return None }
    let mid = [0, 1, 2].map(|c| { let mut s: Vec<i32> = v.iter().map(|p| p[c]).collect(); s.sort_unstable(); s[s.len() / 2] });
    (v.iter().filter(|p| (0..3).all(|c| (p[c] - mid[c]).abs() < 45)).count() * 100 > v.len() * 92).then_some(mid)
}

fn seams(o: &Pic, r: [usize; 4], tall: bool) -> Vec<usize> {
    let n = if tall { r[2] } else { r[3] };
    let far = |a: [i32; 3], b: [i32; 3]| (0..3).map(|c| (a[c] - b[c]).abs()).max().unwrap() > 40;
    let mut runs: Vec<(usize, usize, [i32; 3])> = vec![];
    for i in 0..n {
        let Some(c) = plain(o, r, i, tall) else { continue };
        match runs.last_mut() { Some(l) if l.1 + 1 == i && !far(l.2, c) => l.1 = i, _ => runs.push((i, i, c)) }
    }
    // 兩條緊鄰、顏色不同的細框線，中間可以隔著幾個像素的縫
    let slim = |l: &(usize, usize, [i32; 3])| l.1 - l.0 < (n / 16).max(3);
    let mut out: Vec<usize> = vec![];
    for (k, a) in runs.iter().enumerate() {
        for b in runs[k + 1..].iter().take(3) {
            let cut = (a.1 + b.0 + 1) / 2;
            if b.0 - a.1 > 7 || !slim(a) || !slim(b) || !far(a.2, b.2) || cut < n / 25 + 4 || cut + n / 25 + 4 > n { continue }
            match out.last_mut() { Some(l) if cut - *l < 10 => *l = (*l + cut) / 2, _ => out.push(cut) }
        }
    }
    out
}

fn split(o: &Pic, r: [usize; 4], deep: u8, out: &mut Vec<[usize; 4]>) {
    for tall in [true, false] {
        let c = if deep < 4 { seams(o, r, tall) } else { vec![] };
        if c.is_empty() { continue }
        let n = if tall { r[2] } else { r[3] };
        let mut a = 0;
        for b in c.into_iter().chain([n]) {
            if b > a + 7 { split(o, if tall { [r[0] + a, r[1], b - a, r[3]] } else { [r[0], r[1] + a, r[2], b - a] }, deep + 1, out) }
            a = b;
        }
        return;
    }
    out.push(r);
}

/// 圖上每一面長方形的屏：左、上、寬、高（縮小後的格子）
pub fn panes(o: &Pic) -> Vec<[usize; 4]> {
    let mut out = vec![];
    for b in blobs(o.gw, o.gh, |i| o.mask[i]) {
        if b.len() * 250 < o.gw * o.gh { continue }
        let mut on = std::collections::HashSet::new();
        let mut r = [o.gw, o.gh, 0, 0];
        for i in b { on.insert(i); let (x, y) = (i % o.gw, i / o.gw); r = [r[0].min(x), r[1].min(y), r[2].max(x + 1), r[3].max(y + 1)] }
        // 黏在旁邊的標註（箭頭、文字）去掉：邊緣那一行有一半以上才算屏
        let row = |y: usize, r: [usize; 4]| (r[0]..r[2]).filter(|x| on.contains(&(y * o.gw + x))).count() * 2 > r[2] - r[0];
        let col = |x: usize, r: [usize; 4]| (r[1]..r[3]).filter(|y| on.contains(&(y * o.gw + x))).count() * 2 > r[3] - r[1];
        while r[1] < r[3] && !row(r[1], r) { r[1] += 1 }
        while r[1] < r[3] && !row(r[3] - 1, r) { r[3] -= 1 }
        while r[0] < r[2] && !col(r[0], r) { r[0] += 1 }
        while r[0] < r[2] && !col(r[2] - 1, r) { r[2] -= 1 }
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        let full = (r[1]..r[3]).map(|y| (r[0]..r[2]).filter(|x| on.contains(&(y * o.gw + x))).count()).sum::<usize>();
        if w < 12 || h < 12 || full * 100 < w * h * 88 { continue }
        split(o, [r[0], r[1], w, h], 0, &mut out);
    }
    out.sort_by_key(|r| (r[1] / 16, r[0]));
    out
}

// ---------- 讀圖上的字 ----------

fn crop(o: &Pic, r: [usize; 4]) -> image::RgbImage {
    image::RgbImage::from_fn(r[2] as u32, r[3] as u32, |x, y| { let i = ((y as usize + r[1]) * o.gw + x as usize + r[0]) * 4; image::Rgb([o.rgba[i], o.rgba[i + 1], o.rgba[i + 2]]) })
}

fn has_letter(s: &str) -> bool { s.chars().filter(|c| c.is_alphabetic()).count() > 0 }

/// 每面屏的名稱；圖是縮圖時，也回傳第一張 output 實際的影片尺寸
fn label(outs: &[Pic], cells: &[(usize, [usize; 4])], book: &Manual, step: &dyn Fn(String)) -> (Vec<Pane>, Option<(u32, u32)>) {
    step(format!("讀圖上的屏名（{} 面）", cells.len()));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut texts: Vec<(usize, Vec<ai::Text>)> = std::thread::scope(|s| {
        let h: Vec<_> = (0..std::thread::available_parallelism().map_or(2, |n| n.get()).min(6)).map(|_| s.spawn(|| {
            let mut v = vec![];
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((o, r)) = cells.get(i) else { return v };
                let pic = crop(&outs[*o], *r);
                let read = |long: f32| ai::reader().and_then(|a| a.read(&pic, long).ok()).unwrap_or_default();
                let mut t = read(960.);
                // 特別大的字，縮小一點反而認得出來
                if !t.iter().any(|x| x.sure > 0.5 && has_letter(&x.text) && x.at[3] - x.at[1] > 0.08 * r[3] as f32) { t.extend(read(480.)) }
                v.push((i, t));
            }
        })).collect();
        h.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    texts.sort_by_key(|t| t.0);
    if texts.len() < cells.len() { texts = (0..cells.len()).map(|i| (i, vec![])).collect() }
    let texts: Vec<Vec<ai::Text>> = texts.into_iter().map(|t| t.1).collect();
    // 小模型偶爾會漏掉連字號（LIFTE）：同場別面屏有 LIFT-A 的寫法，就照那個補
    let stems: std::collections::HashSet<String> = texts.iter().flatten().filter_map(|t| t.text.rsplit_once('-').filter(|x| has_letter(x.0) && (1..=2).contains(&x.1.chars().count())).map(|x| x.0.to_string())).collect();
    let mut texts = texts;
    for t in texts.iter_mut().flatten() {
        if let Some(s) = stems.iter().find(|s| t.text.strip_prefix(s.as_str()).is_some_and(|r| (1..=2).contains(&r.chars().count()) && r.chars().all(|c| c.is_alphanumeric()))) { t.text.insert(s.len(), '-') }
    }
    let tidy = |s: &str| s.to_uppercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    // 每面屏都有的字是公司標誌之類，不是屏名
    let mut often: HashMap<String, usize> = HashMap::new();
    for t in &texts { for s in t.iter().map(|x| tidy(&x.text)).collect::<std::collections::HashSet<_>>() { *often.entry(s).or_default() += 1 } }
    let mut factor: Vec<f32> = vec![];
    let mut out = vec![];
    for (n, ((o, r), t)) in cells.iter().zip(&texts).enumerate() {
        let pic = &outs[*o];
        let k = pic.w as f32 / pic.gw as f32;
        let px = r.map(|x| x as f32 * k);
        for (w, h) in t.iter().filter_map(|x| crate::stage::pixels(&x.text.replace(' ', "").to_lowercase())) {
            let (a, b) = (w as f32 / px[2], h as f32 / px[3]);
            if (a / b - 1.).abs() < 0.04 && a > 0.9 { factor.push((a * b).sqrt()) }
        }
        let tall = |x: &ai::Text| x.at[3] - x.at[1];
        let mut names: Vec<&ai::Text> = t.iter().filter(|x| x.sure > 0.5 && has_letter(&x.text) && (cells.len() < 4 || often[&tidy(&x.text)] * 2 < cells.len()) && x.text.chars().count() <= 24 && crate::stage::pixels(&x.text).is_none()).collect();
        names.sort_by(|a, b| tall(b).total_cmp(&tall(a)));
        let known = names.iter().find_map(|x| book.find(&x.text));
        let name = known.map(|e| e.1.to_string()).or_else(|| names.first().filter(|x| tall(x) > 0.08 * r[3] as f32).map(|x| x.text.clone())).unwrap_or_else(|| format!("第 {} 面", n + 1));
        let same = t.iter().filter(|x| { let (a, b) = (tidy(&x.text), tidy(&name)); a == b || (a.len() == b.len() && a.chars().last() == b.chars().last() && a.chars().zip(b.chars()).filter(|c| c.0 != c.1).count() <= 2) }).count();
        let e = known.map(|e| e.0);
        let sides = e.is_some_and(|e| e.note.contains("側面")) || same >= 3;
        out.push(Pane {
            out: *o, r: px, role: e.and_then(|e| e.role).or_else(|| manual::role(&name)), note: e.map(|e| e.note.clone()).unwrap_or_default(),
            fold: sides && px[2] > px[3] * 2.2, max: e.and_then(|e| e.max), group: e.and_then(|e| book.entries.iter().position(|x| x == e)), spot: None, name,
        });
    }
    // 圖上寫的尺寸有「原始」和「製作」兩種，取最接近圖的那一種
    let mut best = (1f32, 0usize);
    for &f in &factor {
        let c = factor.iter().filter(|x| (*x / f - 1.).abs() < 0.02).count();
        if c * 2 >= cells.len().min(factor.len()) && (best.1 == 0 || f < best.0 * 0.95) { best = (f, c) }
    }
    if best.1 > 1 {
        let mut v: Vec<f32> = factor.iter().copied().filter(|x| (x / best.0 - 1.).abs() < 0.02).collect();
        v.sort_by(f32::total_cmp);
        best.0 = v[v.len() / 2];
    }
    // 圖是縮圖：換算成影片尺寸，再用整數的尺寸回推準確的倍率
    let mut full = None;
    if best.1 < 2 || (best.0 - 1.).abs() < 0.02 { best.0 = 1. } else {
        let (w, h) = (outs[0].w, outs[0].h);
        let (a, b) = (w as f32 * best.0, h as f32 * best.0);
        let near = |x: f32, y: u32| (x - y as f32).abs() < y as f32 * 0.008;
        let size = book.sizes.iter().chain(&[(3840, 2160), (1920, 1080), (4096, 2160)]).copied().find(|s| near(a, s.0) && near(b, s.1));
        let (a, b) = size.unwrap_or(((a / 2.).round() as u32 * 2, (b / 2.).round() as u32 * 2));
        best.0 = a as f32 / w as f32;
        full = Some((a, b));
    }
    // 切線的位置差一兩個像素時，以圖上寫的尺寸為準
    for ((p, t), (o, _)) in out.iter_mut().zip(&texts).zip(cells) {
        let cell = outs[*o].w as f32 / outs[*o].gw as f32;
        for (w, h) in t.iter().filter_map(|x| crate::stage::pixels(&x.text.replace(' ', "").to_lowercase())) {
            let (w, h) = (w as f32 / best.0, h as f32 / best.0);
            if (w - p.r[2]).abs() > cell * 4. || (h - p.r[3]).abs() > cell * 4. { continue }
            let snap = |a: f32, had: f32, want: f32, all: f32| if a < cell * 2. { 0. } else if a + had > all - cell * 2. { all - want } else { a + (had - want) / 2. };
            p.r = [snap(p.r[0], p.r[2], w, outs[*o].w as f32), snap(p.r[1], p.r[3], h, outs[*o].h as f32), w, h];
            break;
        }
    }
    (out, full)
}

// ---------- 模型：立面 ----------

/// 立面上的一直行（可能由上下好幾片組成）
struct Column { parts: Vec<usize>, left: V3, end: V3, y0: f32, y1: f32 }
impl Column { fn w(&self) -> f32 { let d = sub(self.end, self.left); d[0].hypot(d[2]) } }

fn at(q: &[f32]) -> V3 { [q[0], q[1], q[2]] }
fn normal(t: &[f32]) -> V3 { norm(cross(sub(at(&t[5..]), at(t)), sub(at(&t[10..]), at(t)))) }
fn size(t: &[f32]) -> f32 { let c = cross(sub(at(&t[5..]), at(t)), sub(at(&t[10..]), at(t))); dot(c, c).sqrt() / 2. }
fn area(p: &Piece) -> f32 { p.vertices.chunks_exact(15).map(size).sum() }

/// 朝觀眾（+Z）的直立三角形；有厚度的屏只取正面那一層
fn front(p: &Piece) -> Vec<usize> {
    let up: Vec<(usize, V3)> = p.vertices.chunks_exact(15).enumerate().map(|(i, t)| (i, normal(t))).filter(|(_, n)| n[1].abs() < 0.2 && n[2].abs() > 0.2).collect();
    let both = up.iter().any(|x| x.1[2] > 0.) && up.iter().any(|x| x.1[2] < 0.);
    up.into_iter().filter(|x| !both || x.1[2] > 0.).map(|x| x.0).collect()
}

fn column(i: usize, p: &Piece) -> Option<Column> {
    let f = front(p);
    let tri = |k: usize| &p.vertices[k * 15..k * 15 + 15];
    let a: f32 = f.iter().map(|&k| size(tri(k))).sum();
    if a < 0.15 || a < area(p) * 0.3 { return None }
    let mut n = [0f32; 3];
    for &k in &f { let (m, s) = (normal(tri(k)), size(tri(k))); for c in 0..3 { n[c] += m[c] * m[2].signum() * s } }
    let right = norm(cross([0., 1., 0.], norm([n[0], 0., n[2]])));
    let (mut l, mut e, mut y) = ((f32::MAX, [0.; 3]), (f32::MIN, [0.; 3]), (f32::MAX, f32::MIN));
    for q in f.iter().flat_map(|&k| tri(k).chunks_exact(5)) {
        let s = dot(at(q), right);
        if s < l.0 { l = (s, at(q)) }
        if s > e.0 { e = (s, at(q)) }
        y = (y.0.min(q[1]), y.1.max(q[1]));
    }
    let (w, h) = (e.0 - l.0, y.1 - y.0);
    (w > 0.3 && h > 0.3 && a > w * h * 0.8).then_some(Column { parts: vec![i], left: l.1, end: e.1, y0: y.0, y1: y.1 })
}

/// 主要的 LED 牆：同樣高度的立面裡面積最大的一組，由左到右
fn wall(pieces: &[Piece]) -> Vec<Column> {
    let mut cols: Vec<Column> = vec![];
    let near = |a: V3, b: V3| (a[0] - b[0]).hypot(a[2] - b[2]) < 0.12;
    let mut one: Vec<Column> = pieces.iter().enumerate().filter_map(|(i, p)| column(i, p)).collect();
    one.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    for c in one {
        match cols.iter_mut().find(|d| near(d.left, c.left) && near(d.end, c.end) && (c.y0 - d.y1).abs() < 0.1) { Some(d) => { d.y1 = c.y1; d.parts.extend(c.parts) } None => cols.push(c) }
    }
    let like = |a: &Column, b: &Column| (a.y0 - b.y0).abs() < 0.15 && (a.y1 - b.y1).abs() < 0.15;
    let total = |a: &Column| cols.iter().filter(|b| like(a, b)).map(|b| b.w() * (b.y1 - b.y0)).sum::<f32>();
    let Some(best) = (0..cols.len()).max_by(|&a, &b| total(&cols[a]).total_cmp(&total(&cols[b]))) else { return vec![] };
    let keep: Vec<bool> = (0..cols.len()).map(|i| like(&cols[best], &cols[i])).collect();
    let mut out: Vec<Column> = cols.into_iter().zip(keep).filter(|x| x.1).map(|x| x.0).collect();
    out.sort_by(|a, b| (a.left[0] + a.end[0]).total_cmp(&(b.left[0] + b.end[0])));
    // 同一個位置重複的（正反兩份）只留一份
    out.dedup_by(|b, a| near(a.left, b.left) && near(a.end, b.end));
    out
}

/// 由左到右把直行分給每面屏；回傳每面屏的 (起, 迄) 與總誤差
fn share(cols: &[Column], want: &[f32]) -> Option<(f32, Vec<(usize, usize)>)> {
    let (n, m) = (cols.len(), want.len());
    if m == 0 || n < m { return None }
    let mut sum = vec![0f32];
    for c in cols { sum.push(sum.last().unwrap() + c.w()) }
    let mut best = vec![vec![(f32::MAX, 0usize); n + 1]; m + 1];
    best[0][0].0 = 0.;
    for k in 1..=m { for e in k..=n { for s in k - 1..e {
        if best[k - 1][s].0 == f32::MAX { continue }
        // 在同樣寬的零件中間切開，比較不可能是屏的分界
        let odd = if s > 0 && (cols[s - 1].w() / cols[s].w() - 1.).abs() < 0.05 && cols[s].w() < want[k - 1] * 0.6 { 0.05 } else { 0. };
        let c = best[k - 1][s].0 + ((sum[e] - sum[s]) / want[k - 1]).ln().abs() + odd;
        if c < best[k][e].0 { best[k][e] = (c, s) }
    } } }
    let mut out = vec![];
    let mut e = n;
    for k in (1..=m).rev() { let s = best[k][e].1; out.push((s, e)); e = s }
    out.reverse();
    (best[m][n].0 < f32::MAX).then_some((best[m][n].0, out))
}

fn side(name: &str) -> i32 { match auto::tokens(name).last().map(|s| s.as_str()) { Some("l" | "left" | "左") => -1, Some("r" | "right" | "右") => 1, _ => 0 } }

/// 牆上的屏由左到右的順序：有 input 就照 input，沒有就試所有排法，看左右、寬度與圖上的相鄰關係
fn order(p: &[Pane], ids: &[usize], cols: &[Column], want: &dyn Fn(usize) -> f32) -> Vec<usize> {
    let mut v = ids.to_vec();
    if v.iter().all(|&i| p[i].spot.is_some()) || v.len() > 8 {
        v.sort_by(|&a, &b| p[a].spot.map_or(p[a].r[0], |s| s[0]).total_cmp(&p[b].spot.map_or(p[b].r[0], |s| s[0])));
        return v;
    }
    fn all(v: &mut Vec<usize>, k: usize, f: &mut dyn FnMut(&[usize])) { if k == v.len() { f(v); return } for i in k..v.len() { v.swap(k, i); all(v, k + 1, f); v.swap(k, i) } }
    let mut best = (f32::MAX, v.clone());
    all(&mut v, 0, &mut |v| {
        let n = v.len() as f32;
        let mut c = 0.;
        for (k, &i) in v.iter().enumerate() { let s = side(&p[i].name) as f32; let x = (k as f32 + 0.5) / n - 0.5; if s * x < 0. { c += 1. } }
        for w in v.windows(2) {
            let (a, b) = (&p[w[0]], &p[w[1]]);
            if a.out == b.out { let gap = b.r[0] - a.r[0] - a.r[2]; c += if gap.abs() < a.r[2] * 0.02 + 6. { -0.3 } else if gap < 0. { 0.5 } else { 0. } }
        }
        if c < best.0 + 0.5 { if let Some(s) = share(cols, &v.iter().map(|&i| want(i)).collect::<Vec<_>>()) { if c + s.0 < best.0 { best = (c + s.0, v.to_vec()) } } }
    });
    best.1
}

// ---------- 模型：水平面 ----------

/// 一塊水平的零件：左、後、右、前，與高度
struct Slab { piece: usize, b: [f32; 4], y: f32 }

fn slabs(pieces: &[Piece]) -> Vec<Slab> {
    pieces.iter().enumerate().filter_map(|(i, p)| {
        if !p.vertices.chunks_exact(15).all(|t| { let n = normal(t); n == [0.; 3] || n[1].abs() > 0.99 }) { return None }
        let b = p.vertices.chunks_exact(5).fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, q| [b[0].min(q[0]), b[1].min(q[2]), b[2].max(q[0]), b[3].max(q[2])]);
        let (w, h) = (b[2] - b[0], b[3] - b[1]);
        (w > 0.8 && h > 0.8 && area(p) > w * h * 0.7).then_some(Slab { piece: i, b, y: p.vertices[1] })
    }).collect()
}

/// 依左右順序，從 list 挑出大小最像的幾塊；回傳平均誤差
fn pick(list: &[&Slab], want: &[[f32; 2]]) -> Option<(f32, Vec<usize>)> {
    let (n, m) = (list.len(), want.len());
    let mid = |k: usize| (list[k].b[0] + list[k].b[2]) / 2.;
    let cost = |k: usize, w: [f32; 2]| ((list[k].b[2] - list[k].b[0]) / w[0]).ln().abs() + ((list[k].b[3] - list[k].b[1]) / w[1]).ln().abs();
    let mut best: Vec<Vec<(f32, usize)>> = vec![vec![(f32::MAX, 0); n]; m];
    for j in 0..m { for k in 0..n {
        let c = cost(k, want[j]);
        if j == 0 { best[0][k] = (c, 0); continue }
        for i in 0..k { if best[j - 1][i].0 < f32::MAX && mid(k) - mid(i) > 0.3 {
            // 一排升降台大小應該一致：圖上一樣大的，模型也要一樣大
            let even = if want[j] == want[j - 1] { ((list[k].b[2] - list[k].b[0]) / (list[i].b[2] - list[i].b[0])).ln().abs() + (list[k].b[1] - list[i].b[1]).abs() * 0.1 } else { 0. };
            let t = best[j - 1][i].0 + c + even;
            if t < best[j][k].0 { best[j][k] = (t, i) }
        } }
    } }
    let mut k = (0..n).min_by(|&a, &b| best[m - 1][a].0.total_cmp(&best[m - 1][b].0))?;
    let total = best[m - 1][k].0;
    if total == f32::MAX { return None }
    let mut out = vec![];
    for j in (0..m).rev() { out.push(k); k = best[j][k].1 }
    out.reverse();
    Some((total / m as f32, out))
}

/// 朝上的大片台面
struct Decks { tri: Vec<([V3; 3], f32)> }
impl Decks {
    fn new(pieces: &[Piece], skip: &dyn Fn(usize) -> bool) -> Decks {
        Decks { tri: pieces.iter().enumerate().filter(|(i, p)| !skip(*i) && area(p) > 10.).flat_map(|x| x.1.vertices.chunks_exact(15)).filter(|t| normal(t)[1].abs() > 0.98).map(|t| ([at(t), at(&t[5..]), at(&t[10..])], (t[1] + t[6] + t[11]) / 3.)).collect() }
    }
    /// 這個位置最高的台面
    fn top(&self, x: f32, z: f32, limit: f32) -> Option<f32> {
        self.tri.iter().filter(|t| t.1 < limit && { let e = |a: V3, b: V3| (b[0] - a[0]) * (z - a[2]) - (b[2] - a[2]) * (x - a[0]); let v = [e(t.0[0], t.0[1]), e(t.0[1], t.0[2]), e(t.0[2], t.0[0])]; v.iter().all(|x| *x >= 0.) || v.iter().all(|x| *x <= 0.) }).map(|t| t.1).max_by(f32::total_cmp)
    }
    /// 圓形台面的圓心與半徑；need 是至少要多大的半徑
    fn round(&self, need: f32) -> Option<([f32; 3], f32)> {
        const C: f32 = 0.1;
        let mut levels: Vec<f32> = self.tri.iter().map(|t| t.1).collect();
        levels.sort_by(f32::total_cmp);
        levels.dedup_by(|a, b| (*a - *b).abs() < 0.03);
        let mut best: Option<(f32, [f32; 3], f32)> = None;
        for y in levels {
            let list: Vec<&[V3; 3]> = self.tri.iter().filter(|t| (t.1 - y).abs() < 0.03).map(|t| &t.0).collect();
            let b = list.iter().flat_map(|t| t.iter()).fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, q| [b[0].min(q[0]), b[1].min(q[2]), b[2].max(q[0]), b[3].max(q[2])]);
            let (w, h) = (((b[2] - b[0]) / C).ceil() as usize + 2, ((b[3] - b[1]) / C).ceil() as usize + 2);
            if (w.min(h) as f32) * C < need * 2. || w * h > 4_000_000 { continue }
            let mut on = vec![false; w * h];
            for t in list {
                let p = t.map(|q| [(q[0] - b[0]) / C + 1., (q[2] - b[1]) / C + 1.]);
                let lim = |k: usize, top: usize| (p.iter().map(|q| q[k]).fold(f32::MAX, f32::min).max(0.) as usize, (p.iter().map(|q| q[k]).fold(0., f32::max).ceil() as usize).min(top));
                let ((x0, x1), (y0, y1)) = (lim(0, w), lim(1, h));
                for gy in y0..y1 { for gx in x0..x1 {
                    let c = [gx as f32 + 0.5, gy as f32 + 0.5];
                    let e = |a: [f32; 2], b: [f32; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                    let v = [e(p[0], p[1]), e(p[1], p[2]), e(p[2], p[0])];
                    if v.iter().all(|x| *x >= -1e-3) || v.iter().all(|x| *x <= 1e-3) { on[gy * w + gx] = true }
                } }
            }
            // 從每個格子往外走 48 個方向；大多數方向在同樣距離碰到邊，就是圓形
            let ray = |x: f32, y: f32, n: usize| -> Vec<f32> {
                (0..n).map(|k| { let (s, c) = (k as f32 / n as f32 * std::f32::consts::TAU).sin_cos(); let mut r = 0.; loop { let (a, b) = (x + c * r, y + s * r); if a < 0. || b < 0. || a >= w as f32 || b >= h as f32 || !on[b as usize * w + a as usize] { return r } r += 0.5 } }).collect()
            };
            let near = (0.4 / C) as usize;
            for gy in (0..h).step_by(near / 2) { for gx in (0..w).step_by(near / 2) {
                if !on[gy * w + gx] { continue }
                // 先看 8 個方向，明顯不圓的跳過
                let q = ray(gx as f32 + 0.5, gy as f32 + 0.5, 8);
                if q.iter().filter(|a| q.iter().filter(|b| (*a - *b).abs() < 0.12 * **a).count() >= 5).count() < 5 { continue }
                let r = ray(gx as f32 + 0.5, gy as f32 + 0.5, 48);
                let mut s = r.clone();
                s.sort_by(f32::total_cmp);
                let m = s[s.len() / 2];
                if m * C < need || m * C > need * 3. { continue }
                let round = r.iter().filter(|v| (*v / m - 1.).abs() < 0.08).count() as f32 / 48.;
                if round > best.map_or(0.7, |b| b.0) { best = Some((round, [b[0] + (gx as f32 - 0.5) * C, y, b[1] + (gy as f32 - 0.5) * C], m * C)) }
            } }
        }
        best.map(|b| (b.1, b.2))
    }
}

// ---------- 組合 ----------

/// 這批 output 是不是「一張裡有好幾面屏」；是的話回傳每張切出來的屏
pub fn cells(outs: &[Pic]) -> Vec<(usize, [usize; 4])> { outs.iter().enumerate().flat_map(|(i, o)| panes(o).into_iter().map(move |r| (i, r))).collect() }

/// 每面屏在 input 裡的位置
pub fn spots(input: &Pic, outs: &[Pic], cells: &[(usize, [usize; 4])]) -> Vec<Option<auto::Spot>> {
    let crops: Vec<Pic> = cells.iter().map(|(o, r)| { let k = outs[*o].w as f32 / outs[*o].gw as f32; outs[*o].part(*r, r.map(|x| x as f32 * k)) }).collect();
    auto::locate(input, &crops).1
}

fn quad(p: [[f32; 5]; 4]) -> Vec<f32> { [p[0], p[1], p[2], p[0], p[2], p[3]].concat() }

pub fn run(mut stage: Stage, pieces: Vec<Piece>, spots: Vec<Option<auto::Spot>>, outs: Vec<Pic>, cells: Vec<(usize, [usize; 4])>, book: &Manual, step: &dyn Fn(String)) -> Res<Outcome> {
    let (mut p, full) = label(&outs, &cells, book, step);
    let log = std::env::var_os("HAP_AUTO_LOG").is_some();
    for (q, s) in p.iter_mut().zip(spots) { q.spot = s.map(|s| [s.x, s.y, s.w, s.h]) }
    if log { for q in &p { eprintln!("{} {:?} {:?} fold {} spot {:?} {}", q.name, q.r.map(|x| x.round()), q.role, q.fold, q.spot.map(|s| s.map(|x| x.round())), q.note) } }
    // 圖是縮圖時，影片尺寸照圖上寫的
    let factor = full.map_or(1., |f| f.0 as f32 / outs[0].w as f32);
    if let Some(f) = full {
        let (w, h) = (outs[0].w, outs[0].h);
        for s in &mut stage.screens { (s.width, s.height) = if (s.width, s.height) == (w, h) { f } else { ((s.width as f32 * factor / 2.).round() as u32 * 2, (s.height as f32 * factor / 2.).round() as u32 * 2) } }
    }
    let uv = |q: &Pane, u: f32, v: f32| { let o = &outs[q.out]; [(q.r[0] + u * q.r[2]) / o.w as f32, (q.r[1] + v * q.r[3]) / o.h as f32] };
    let mut state: Vec<(Sure, String)> = p.iter().map(|_| (Sure::No, String::new())).collect();
    let mut used = vec![false; pieces.len()];
    let mut new: Vec<Piece> = vec![];
    step("比對模型".into());

    // --- 牆 ---
    let cols = wall(&pieces);
    let mut walls: Vec<usize> = (0..p.len()).filter(|&i| p[i].role == Some(Role::Wall)).collect();
    let tall = |v: &[usize]| v.iter().map(|&i| p[i].r[3]).fold(0., f32::max);
    let h = if walls.is_empty() { tall(&(0..p.len()).filter(|&i| p[i].role.is_none()).collect::<Vec<_>>()) } else { tall(&walls) };
    walls.extend((0..p.len()).filter(|&i| p[i].role.is_none() && (p[i].r[3] / h - 1.).abs() < 0.06));
    walls.retain(|&i| (p[i].r[3] / h - 1.).abs() < 0.12); // 其他高度的立屏（控台、側邊）另外處理
    let mut metre = 0.0039 * 2.; // 每像素幾公尺；牆的高度最可靠
    if let Some(c) = cols.first().filter(|_| !walls.is_empty()) {
        let high = c.y1 - c.y0;
        metre = high / h;
        let want = |i: usize| p[i].r[2] * high / p[i].r[3];
        let v = order(&p, &walls, &cols, &want);
        if let Some((cost, seg)) = share(&cols, &v.iter().map(|&i| want(i)).collect::<Vec<_>>()) {
            if log { eprintln!("wall {} columns, {high:.2} m, cost {cost:.2}, {:?}", cols.len(), seg) }
            for (&i, &(s, e)) in v.iter().zip(&seg) {
                let total: f32 = cols[s..e].iter().map(|c| c.w()).sum();
                let mut x = 0.;
                for (n, c) in cols[s..e].iter().enumerate() {
                    let d = norm(sub([c.end[0], 0., c.end[2]], [c.left[0], 0., c.left[2]]));
                    for (k, &j) in c.parts.iter().enumerate() {
                        let src = &pieces[j];
                        let mut v = vec![];
                        for t in front(src) { for q in src.vertices[t * 15..t * 15 + 15].chunks_exact(5) {
                            let a = (x + dot(sub(at(q), c.left), d)) / total;
                            let t = uv(&p[i], a.clamp(0., 1.), ((c.y1 - q[1]) / (c.y1 - c.y0)).clamp(0., 1.));
                            v.extend([q[0], q[1], q[2], t[0], t[1]]);
                        } }
                        auto::face(&mut v);
                        used[j] = true;
                        let name = match (e - s, c.parts.len()) { (1, 1) => p[i].name.clone(), (1, _) => format!("{} {}", p[i].name, c.parts.len() - k), _ => format!("{} {}-{}", p[i].name, n + 1, c.parts.len() - k) };
                        new.push(Piece { name, screen: p[i].out as i32, mapped: true, vertices: v, ..Default::default() });
                    }
                    x += c.w();
                }
                // 模型和圖的寬度差太多，畫面會被拉寬或壓扁，要講清楚
                state[i] = if (total / want(i)).ln().abs() < 0.06 { (Sure::Yes, String::new()) } else { (Sure::Check, format!("模型寬 {total:.1} 公尺，照圖應該是 {:.1} 公尺", want(i))) };
            }
        }
    }

    // 同一塊有兩份（不同材質重疊）時，沒用到的那份會擋在前面，拿掉
    let bound = |q: &Piece| q.vertices.chunks_exact(5).fold(([f32::MAX; 3], [f32::MIN; 3]), |b, q| ([0, 1, 2].map(|k| b.0[k].min(q[k])), [0, 1, 2].map(|k| b.1[k].max(q[k]))));
    let mine: Vec<_> = (0..pieces.len()).filter(|&i| used[i]).map(|i| bound(&pieces[i])).collect();
    let twin: Vec<bool> = pieces.iter().enumerate().map(|(i, q)| { let b = bound(q); !used[i] && mine.iter().any(|m| (0..3).all(|k| b.0[k] > m.0[k] - 0.06 && b.1[k] < m.1[k] + 0.06)) }).collect();
    for (u, t) in used.iter_mut().zip(twin) { *u |= t }

    // --- 升降台與其他水平的屏 ---
    let list = slabs(&pieces);
    let mut rest: Vec<usize> = (0..p.len()).filter(|&i| state[i].0 == Sure::No && p[i].role != Some(Role::Wall)).collect();
    rest.sort_by(|&a, &b| p[a].spot.map_or(p[a].r[0], |s| s[0]).total_cmp(&p[b].spot.map_or(p[b].r[0], |s| s[0])));
    let mut rows: Vec<Vec<usize>> = vec![];
    for i in rest {
        let same = |j: usize| match (p[i].spot, p[j].spot) { (Some(a), Some(b)) => (a[1] - b[1]).abs() < a[3].min(b[3]) * 0.3 && (a[3] / b[3] - 1.).abs() < 0.2, _ => p[i].group == p[j].group && p[i].role == p[j].role };
        match rows.iter_mut().find(|r| same(r[0])) { Some(r) => r.push(i), None => rows.push(vec![i]) }
    }
    // 沒有 input 時照屏名排（A、B、C；L、M、R）
    for r in &mut rows {
        if r.iter().all(|&i| p[i].spot.is_some()) { continue }
        let sides = r.iter().any(|&i| side(&p[i].name) < 0) && r.iter().any(|&i| side(&p[i].name) > 0); // 左、中、右
        r.sort_by_key(|&i| if sides { format!("{}", side(&p[i].name) + 1) } else { auto::tokens(&p[i].name).last().map_or(String::new(), |x| format!("{x:0>4}")) });
    }
    let top = |i: usize| { let (w, h) = (p[i].r[2] * metre, p[i].r[3] * metre); [if p[i].fold { w / 3. } else { w }, h] };
    let deck = Decks::new(&pieces, &|i| used[i]);
    let wall_top = cols.first().map_or(f32::MAX, |c| c.y0 + 1.);
    while !rows.is_empty() {
        let free: Vec<&Slab> = { let mut v: Vec<&Slab> = list.iter().filter(|s| !used[s.piece]).collect(); v.sort_by(|a, b| (a.b[0] + a.b[2]).total_cmp(&(b.b[0] + b.b[2]))); v };
        let tries: Vec<Option<(f32, Vec<usize>)>> = rows.iter().map(|r| pick(&free, &r.iter().map(|&i| top(i)).collect::<Vec<_>>()).filter(|x| x.0 < 0.55)).collect();
        let Some(k) = (0..rows.len()).filter(|&k| tries[k].is_some()).min_by(|&a, &b| tries[a].as_ref().unwrap().0.total_cmp(&tries[b].as_ref().unwrap().0)) else { break };
        let (row, got) = (rows.remove(k), tries[k].clone().unwrap().1);
        for (&i, &g) in row.iter().zip(&got) {
            let s = free[g];
            used[s.piece] = true;
            let ([x0, z0, x1, z1], w) = (s.b, top(i));
            // 模型把升降台畫在地面、蓋在舞台下面：移到台面上，不然看不到
            let floor = deck.top((x0 + x1) / 2., (z0 + z1) / 2., wall_top).filter(|y| *y > s.y - 0.05);
            let y = floor.map_or(s.y, |y| y + 0.03);
            let (a, b) = if p[i].fold { (1. / 3., 2. / 3.) } else { (0., 1.) };
            let mut v = vec![];
            for q in pieces[s.piece].vertices.chunks_exact(5) { let t = uv(&p[i], a + (q[0] - x0) / (x1 - x0) * (b - a), (q[2] - z0) / (z1 - z0)); v.extend([q[0], y, q[2], t[0], t[1]]) }
            auto::face(&mut v);
            let lift = if p[i].role == Some(Role::Lift) {
                let long = p[i].r[2] / 3. * metre;
                stage.lifts.push(Lift { name: p[i].name.clone(), group: "升降台".into(), min: 0., max: p[i].max.unwrap_or(if p[i].fold { (long * 10.).round() / 10. } else { 2. }), kind: Move::Up, body: true });
                stage.lifts.len() as i32 - 1
            } else { -1 };
            let base = Piece { screen: p[i].out as i32, lift, mapped: true, ..Default::default() };
            new.push(Piece { name: p[i].name.clone(), vertices: v, ..base.clone() });
            if p[i].fold {
                // 展開圖的左右兩段往下折，貼在台子的左右側
                let low = y - p[i].r[2] / 3. * metre;
                let c = |x: f32, y: f32, z: f32, u: f32, v: f32| { let t = uv(&p[i], u, v); [x, y, z, t[0], t[1]] };
                for (n, x, u, d) in [("左側", x0, 1. / 3., 0.), ("右側", x1, 2. / 3., 1.)] {
                    let mut v = quad([c(x, y, z0, u, 0.), c(x, y, z1, u, 1.), c(x, low, z1, d, 1.), c(x, low, z0, d, 0.)]);
                    auto::face(&mut v);
                    new.push(Piece { name: format!("{} {n}", p[i].name), vertices: v, ..base.clone() });
                }
            }
            let off = ((x1 - x0) / w[0]).ln().abs() + ((z1 - z0) / w[1]).ln().abs();
            state[i] = if off < 0.25 { (Sure::Yes, String::new()) } else { (Sure::Check, format!("模型是 {:.1}×{:.1} 公尺，照圖應該是 {:.1}×{:.1} 公尺", x1 - x0, z1 - z0, w[0], w[1])) };
        }
    }

    // --- 模型裡沒有的屏：地屏放到圓形舞台，其他放在舞台旁邊 ---
    let known = p.iter().any(|q| q.spot.is_some());
    let mut taken = false;
    let mut aside = new.iter().flat_map(|q| q.vertices.iter().step_by(5)).copied().fold(0f32, f32::max) + 2.;
    for i in rows.into_iter().flatten().chain((0..p.len()).filter(|&i| state[i].0 == Sure::No && p[i].role == Some(Role::Wall)).collect::<Vec<_>>()) {
        let (w, h) = (p[i].r[2] * metre, p[i].r[3] * metre);
        let base = Piece { name: p[i].name.clone(), screen: p[i].out as i32, mapped: true, ..Default::default() };
        // input 裡沒有、也看不出用途的（燈條、花車的編號圖等），不亂猜
        let stray = known && p[i].spot.is_none() && p[i].role.is_none();
        if stray { state[i] = (Sure::Check, "input 和模型裡都沒有這塊，沒放上舞台（「平面」畫面看得到）".into()); continue }
        if !taken && p[i].role != Some(Role::Wall) {
            if let Some((c, r)) = deck.round(w.min(h) / 2.).filter(|_| p[i].role != Some(Role::Lift)) {
                // 四個角超出圓形的部分裁掉
                let edge: Vec<[f32; 5]> = (0..96).map(|k| {
                    let (s, co) = (k as f32 / 96. * std::f32::consts::TAU).sin_cos();
                    let d = r.min(w / 2. / co.abs().max(1e-4)).min(h / 2. / s.abs().max(1e-4));
                    let (x, z) = (co * d, s * d);
                    let t = uv(&p[i], 0.5 + x / w, 0.5 + z / h);
                    [c[0] + x, c[1] + 0.03, c[2] + z, t[0], t[1]]
                }).collect();
                let t = uv(&p[i], 0.5, 0.5);
                let mut v: Vec<f32> = (0..96).flat_map(|k| [[c[0], c[1] + 0.03, c[2], t[0], t[1]], edge[k], edge[(k + 1) % 96]].concat()).collect();
                auto::face(&mut v);
                new.push(Piece { vertices: v, ..base });
                taken = true;
                state[i] = (Sure::Check, "模型裡沒有這面，照尺寸補在圓形舞台中央".into());
                continue;
            }
        }
        let o = &outs[p[i].out];
        let s = &stage.screens[p[i].out];
        let k = [s.width as f32 / o.w as f32, s.height as f32 / o.h as f32];
        let floor = cols.first().map_or(0., |c| c.y0);
        let r = [p[i].r[0] * k[0], p[i].r[1] * k[1], p[i].r[2] * k[0], p[i].r[3] * k[1]].map(|x| x.round() as u32);
        new.push(Piece { size: Some([w, h]), at: [aside + w / 2., floor + h / 2., 0.], rect: Some(r), ..base });
        aside += w + 1.;
        state[i] = (Sure::No, "模型裡找不到，先放在舞台右邊，請移到正確位置".into());
    }

    // --- 其他零件：台體當佈景，小東西合成一個，不顯示 ---
    let spare: std::collections::HashSet<usize> = list.iter().map(|s| s.piece).collect();
    let (mut small, mut n) = (vec![], 0);
    for (i, q) in pieces.into_iter().enumerate() {
        if used[i] || area(&q) < 0.3 { continue } // 螺絲、琴鍵之類的碎件不留，場次檔才不會太大
        let low = q.vertices.iter().skip(1).step_by(5).copied().fold(f32::MAX, f32::min);
        if area(&q) > 5. && low < wall_top && !spare.contains(&i) { new.push(Piece { show: true, ..q }) } else { small.extend(q.vertices); n += 1 }
    }
    if n > 0 { new.push(Piece { name: format!("其他零件（樂器、喇叭等 {n} 個）"), vertices: small, ..Default::default() }) }
    stage.pieces = new;

    let mut found = vec![];
    for o in 0..outs.len() {
        let mine: Vec<usize> = (0..p.len()).filter(|&i| p[i].out == o).collect();
        let sure = if mine.iter().any(|&i| state[i].0 == Sure::No) || mine.is_empty() { Sure::No } else if mine.iter().any(|&i| state[i].0 == Sure::Check) { Sure::Check } else { Sure::Yes };
        let text = if mine.is_empty() { "圖上切不出屏".into() } else { mine.iter().map(|&i| if state[i].1.is_empty() { format!("{}：對好了", p[i].name) } else { format!("{}：{}", p[i].name, state[i].1) }).collect::<Vec<_>>().join("\n") };
        found.push(Found { screen: o, sure, text });
    }
    let count = |s: Sure| state.iter().filter(|x| x.0 == s).count();
    let mut note = format!("{} 張 output 裡有 {} 面屏：{} 面自動對好", outs.len(), p.len(), count(Sure::Yes));
    if count(Sure::Check) > 0 { note += &format!("，{} 面請確認", count(Sure::Check)) }
    if count(Sure::No) > 0 { note += &format!("，{} 面要手動指定", count(Sure::No)) }
    if factor != 1. { note += &format!("。圖是縮圖，影片尺寸照圖上寫的算（{}×{}）", stage.screens[0].width, stage.screens[0].height) }
    if ai::reader().is_none() { note += "。這個版本沒有認字功能，屏名請自己改" }
    let extra: Vec<&str> = book.entries.iter().flat_map(|e| &e.names).filter(|n| !p.iter().any(|q| &q.name == *n)).map(|s| s.as_str()).collect();
    if !extra.is_empty() && extra.len() < 12 { note += &format!("。說明書有、圖上沒有：{}", extra.join("、")) }
    let guides = outs.into_iter().map(auto::guide).collect();
    Ok(Outcome { stage, found, guides, note })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(o: V3, r: V3, d: V3, name: &str) -> Piece {
        let mut v = vec![];
        for (a, b) in [(0., 0.), (0., 1.), (1., 1.), (0., 0.), (1., 1.), (1., 0.)] { v.extend([0, 1, 2].map(|k| o[k] + r[k] * a + d[k] * b)); v.extend([a, b]) }
        Piece { name: name.into(), mapped: true, vertices: v, ..Default::default() }
    }

    /// 一張畫布裡有左右兩面相鄰的牆與一塊地台，旁邊有標註文字；圖上沒有屏名
    #[test]
    fn unpacks_a_canvas() {
        let dir = std::env::temp_dir().join(format!("canvas-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 有色框的棋盤格
        let tile = |x: u32, y: u32, w: u32, h: u32, frame: [u8; 3], c: [u8; 3]| if x < 5 || y < 5 || x + 5 >= w || y + 5 >= h { frame } else if (x / 40 + y / 40) % 2 == 0 { c } else { c.map(|v| v / 3) };
        let left = |x, y| tile(x, y, 600, 400, [250, 240, 60], [90, 60, 200]);
        let right = |x, y| tile(x, y, 400, 400, [40, 200, 220], [200, 80, 40]);
        let deck = |x, y| tile(x, y, 300, 200, [240, 90, 200], [60, 180, 90]);
        let save = |n: &str, w, h, f: &dyn Fn(u32, u32) -> [u8; 3]| { let p = dir.join(n); image::RgbImage::from_fn(w, h, |x, y| image::Rgb(f(x, y))).save(&p).unwrap(); p };
        let files = vec![
            save("a_out-1.png", 1200, 800, &|x, y| match (x, y) { (0..600, 0..400) => left(x, y), (602..1002, 0..400) => right(x - 602, y), (100..400, 600..800) => deck(x - 100, y - 600), (700..720, 500..510) => [255; 3], _ => [0; 3] }),
            save("a_input.png", 1300, 900, &|x, y| match (x, y) { (0..600, 0..400) => left(x, y), (602..1002, 0..400) => right(x - 602, y), (300..600, 500..700) => deck(x - 300, y - 500), _ => [0; 3] }),
        ];
        // 每像素 1 公分；左牆由上下兩片組成，地台畫在舞台底下
        let pieces = vec![
            flat([1., 3., -2.], [4., 0., 0.], [0., -4., 0.], "x1"), flat([-5., 3., -2.], [6., 0., 0.], [0., -2., 0.], "x2"), flat([-5., 1., -2.], [6., 0., 0.], [0., -2., 0.], "x3"),
            flat([-2., -2., 0.], [3., 0., 0.], [0., 0., 2.], "x4"), flat([-8., -1., -3.], [16., 0., 0.], [0., 0., 8.], "x5"),
        ];
        let r = auto::run("t", 30., pieces, &files, &Manual::default(), &|_| {}).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(r.stage.screens.len(), 1);
        let on: Vec<&Piece> = r.stage.pieces.iter().filter(|p| p.screen == 0).collect();
        assert_eq!(on.len(), 4);
        // 每個空間位置對到畫布上的哪個像素
        let px = |p: V3| { let q = on.iter().flat_map(|q| q.vertices.chunks_exact(5)).min_by(|a, b| { let d = |q: &[f32]| { let e = sub(at(q), p); dot(e, e) }; d(a).total_cmp(&d(b)) }).unwrap(); [q[3] * 1200., q[4] * 800.] };
        let near = |a: [f32; 2], b: [f32; 2]| assert!((a[0] - b[0]).abs() < 4. && (a[1] - b[1]).abs() < 4., "{a:?} {b:?}");
        near(px([-5., 3., -2.]), [0., 0.]);
        near(px([-5., -1., -2.]), [0., 400.]);
        near(px([5., 3., -2.]), [1002., 0.]);
        near(px([-2., -0.97, 0.]), [100., 600.]); // 移到台面上，後方是圖的上緣
        near(px([1., -0.97, 2.]), [400., 800.]);
    }
}
