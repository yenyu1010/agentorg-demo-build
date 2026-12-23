//! 舞台（場次）描述：螢幕、模型零件、機關、陣型、視角，以及檔名比對。
use crate::hap::{Clip, Res};
use crate::view::{add, cross, dot, mad, norm, sub, V3};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

fn yes() -> bool { true }

/// 模型的一個零件
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Piece {
    pub name: String,
    pub screen: i32, // 屬於哪面螢幕；-1 沒有
    pub lift: i32,   // 由哪座機關帶動；-1 固定
    pub show: bool,  // 不是螢幕時，當作佈景顯示
    pub mapped: bool, // 模型有貼圖座標
    pub vertices: Vec<f32>, // x,y,z,u,v；公尺；v 由上往下；每 3 點一個三角形
    pub size: Option<[f32; 2]>, // 手動新增的長方形螢幕：寬、高（公尺）
    pub at: V3,      // 位移（公尺）
    pub yaw: f32,
    pub pitch: f32,
    pub rect: Option<[u32; 4]>, // 在影片中的位置：左、上、寬、高（像素）
}
impl Default for Piece {
    fn default() -> Self {
        Piece { name: String::new(), screen: -1, lift: -1, show: false, mapped: false, vertices: vec![], size: None, at: [0.; 3], yaw: 0., pitch: 0., rect: None }
    }
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Screen {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub aliases: Vec<String>,
    pub planar: bool, // 不用模型的貼圖座標，正面投影對滿
    pub turn: u8,     // 影片順時針轉幾個 90 度
    pub mirror: bool,
    pub flip: bool,
    pub back: bool,   // 畫面在模型的另一面
    #[serde(skip_serializing)]
    pub vertices: Vec<f32>, // 算好的三角形；舊版舞台檔直接存在這裡
    #[serde(skip_serializing)]
    pub parts: Vec<i32>,    // 舊版：每個三角形屬於哪座機關
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Move { #[default] Up, X, Z, Spin }
impl Move {
    pub const ALL: [(Move, &'static str); 4] = [(Move::Up, "升降"), (Move::X, "左右移動"), (Move::Z, "前後移動"), (Move::Spin, "水平旋轉")];
    pub fn unit(self) -> &'static str { if self == Move::Spin { "°" } else { " m" } }
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Lift {
    pub name: String,
    pub group: String,
    #[serde(default)]
    pub min: f32,
    pub max: f32,
    #[serde(default, rename = "move")]
    pub kind: Move,
    #[serde(default = "yes")]
    pub body: bool, // 升起時畫出台身
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Preset { pub name: String, pub values: BTreeMap<String, f32> }

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct View { pub name: String, pub yaw: f32, pub pitch: f32, pub dist: f32, pub at: V3 }

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(default)]
pub struct Stage {
    pub name: String,
    pub fps: f64,
    pub screens: Vec<Screen>,
    pub lifts: Vec<Lift>,
    pub pieces: Vec<Piece>,
    pub presets: Vec<Preset>,
    pub views: Vec<View>,
}

/// 由零件算出、可直接繪製的形狀（機關都在 0）
#[derive(Default, Clone)]
pub struct Shape {
    pub pieces: Vec<Vec<f32>>, // 每個零件的三角形，貼圖座標已對應到影片
    pub centers: Vec<V3>,      // 每座機關的旋轉中心
    pub outlines: Vec<Vec<V3>>, // 台身外框線段
}

impl Screen {
    /// HAP 以 4 像素為單位，MP4 以 2 像素為單位，補到倍數的尺寸也視為相符
    pub fn fits(&self, c: &Clip) -> bool {
        let up = |a: u32, b: u32| a == b || a == b.next_multiple_of(4) || a == b.next_multiple_of(2);
        up(c.width, self.width) && up(c.height, self.height)
    }
}

impl Piece {
    pub fn rectangle(name: String, w: f32, h: f32) -> Piece {
        Piece { name, size: Some([w, h]), mapped: true, at: [0., h / 2., 0.], ..Default::default() }
    }

    /// 擺放後的頂點
    fn placed(&self) -> Vec<f32> {
        let mut v = match self.size {
            Some([w, h]) => {
                let p = |u: f32, v: f32| [(u - 0.5) * w, (0.5 - v) * h, 0., u, v];
                [p(0., 0.), p(0., 1.), p(1., 1.), p(0., 0.), p(1., 1.), p(1., 0.)].concat()
            }
            None => self.vertices.clone(),
        };
        if self.at == [0.; 3] && self.yaw == 0. && self.pitch == 0. { return v }
        let c = if self.size.is_some() { [0.; 3] } else { center(&v) };
        let ((sy, cy), (sp, cp)) = (self.yaw.to_radians().sin_cos(), self.pitch.to_radians().sin_cos());
        for q in v.chunks_exact_mut(5) {
            let p = sub([q[0], q[1], q[2]], c);
            let p = [p[0], p[1] * cp + p[2] * sp, p[2] * cp - p[1] * sp]; // 正值往上仰
            let p = [p[0] * cy + p[2] * sy, p[1], p[2] * cy - p[0] * sy];
            q[..3].copy_from_slice(&add(add(p, c), self.at));
        }
        v
    }
}

fn center(v: &[f32]) -> V3 {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in v.chunks_exact(5) { for k in 0..3 { lo[k] = lo[k].min(p[k]); hi[k] = hi[k].max(p[k]) } }
    if v.is_empty() { [0.; 3] } else { [0, 1, 2].map(|k| (lo[k] + hi[k]) / 2.) }
}

/// 剛好看得到全部的中心與鏡頭距離
pub fn around(v: &[f32]) -> (V3, f32) {
    let at = center(v);
    (at, v.chunks_exact(5).map(|q| { let d = sub(pos(q), at); dot(d, d).sqrt() }).fold(1., f32::max) * 2.6)
}

fn pos(q: &[f32]) -> V3 { [q[0], q[1], q[2]] }

/// 從正面看過去攤平成 0–1；水平的當作由上往下看（上方是舞台後方）
fn project_flat(group: &mut [&mut Vec<f32>]) {
    let mut n = [0f32; 3];
    for t in group.iter().flat_map(|v| v.chunks_exact(15)) {
        let c = cross(sub(pos(&t[5..]), pos(t)), sub(pos(&t[10..]), pos(t)));
        n = mad(n, c, if dot(n, c) < 0. { -1. } else { 1. }); // 模型的正反面可能不一致
    }
    let mut n = norm(n);
    if n == [0.; 3] { n = [0., 0., 1.] }
    if n[1].abs() > 0.3 { if n[1] < 0. { n = n.map(|x| -x) } } else if n[2] < -0.01 { n = n.map(|x| -x) } // 朝上或朝觀眾
    let right = if n[1] > 0.95 { [1., 0., 0.] } else { norm(cross([0., 1., 0.], n)) };
    let up = cross(n, right);
    let mut b = [f32::MAX, f32::MIN, f32::MAX, f32::MIN];
    for q in group.iter().flat_map(|v| v.chunks_exact(5)) {
        let (x, y) = (dot(pos(q), right), dot(pos(q), up));
        b = [b[0].min(x), b[1].max(x), b[2].min(y), b[3].max(y)];
    }
    let (w, h) = ((b[1] - b[0]).max(1e-6), (b[3] - b[2]).max(1e-6));
    for q in group.iter_mut().flat_map(|v| v.chunks_exact_mut(5)) {
        let p = pos(q);
        q[3] = (dot(p, right) - b[0]) / w;
        q[4] = (b[3] - dot(p, up)) / h;
    }
}

impl Stage {
    pub fn load(path: &Path) -> Res<Stage> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("無法讀取舞台檔：{e}"))?;
        let mut s: Stage = serde_json::from_str(&s).map_err(|e| format!("舞台檔格式錯誤：{e}"))?;
        s.upgrade();
        let (ns, nl) = (s.screens.len() as i32, s.lifts.len() as i32);
        if !(s.fps > 0. && s.fps <= 240.) || s.screens.iter().any(|x| x.width == 0 || x.height == 0)
            || s.pieces.iter().any(|p| p.vertices.len() % 15 != 0 || p.screen >= ns || p.lift >= nl || !p.vertices.iter().all(|v| v.is_finite())) {
            return Err("舞台檔內容有誤".into());
        }
        if s.name.is_empty() { s.name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned() }
        Ok(s)
    }

    pub fn save(&self, path: &Path) -> Res<()> {
        let e = |e: std::io::Error| format!("無法儲存舞台檔：{e}");
        if let Some(d) = path.parent() { std::fs::create_dir_all(d).map_err(e)? }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string(self).map_err(|e| e.to_string())?).map_err(e)?;
        std::fs::rename(tmp, path).map_err(e)
    }

    /// 舊版舞台檔把三角形存在螢幕裡，依機關拆成零件
    fn upgrade(&mut self) {
        for (k, s) in self.screens.iter_mut().enumerate() {
            let (v, parts) = (std::mem::take(&mut s.vertices), std::mem::take(&mut s.parts));
            let mut by: BTreeMap<i32, Vec<f32>> = BTreeMap::new();
            for (i, t) in v.chunks(15).enumerate() { by.entry(parts.get(i).copied().unwrap_or(-1)).or_default().extend(t) }
            for (lift, vertices) in by {
                let name = self.lifts.get(lift as usize).map_or(s.name.clone(), |l| format!("{} {}", s.name, l.name));
                self.pieces.push(Piece { name, screen: k as i32, lift, mapped: true, vertices, ..Default::default() });
            }
        }
    }

    pub fn shape(&self) -> Shape {
        let mut v: Vec<Vec<f32>> = self.pieces.iter().map(|p| p.placed()).collect();
        for (k, s) in self.screens.iter().enumerate() {
            let mut whole: Vec<&mut Vec<f32>> = vec![];
            for (p, v) in self.pieces.iter().zip(&mut v).filter(|x| x.0.screen == k as i32) {
                if !s.planar && p.mapped { continue }
                if p.rect.is_some() { project_flat(&mut [v]) } else { whole.push(v) }
            }
            if !whole.is_empty() { project_flat(&mut whole) }
        }
        for (p, v) in self.pieces.iter().zip(&mut v) {
            let Some(s) = self.screens.get(p.screen as usize) else { continue };
            for t in v.chunks_exact_mut(15) {
                // 貼圖看得到正字的那一面朝外：v 向下，所以面積為負時是逆時針
                let a = (t[8] - t[3]) * (t[14] - t[4]) - (t[9] - t[4]) * (t[13] - t[3]);
                if (a > 0.) != s.back { for k in 0..5 { t.swap(5 + k, 10 + k) } }
                for q in t.chunks_exact_mut(5) {
                    let (mut u, mut w) = (q[3], q[4]);
                    if s.back != s.mirror { u = 1. - u }
                    if s.flip { w = 1. - w }
                    for _ in 0..s.turn % 4 { (u, w) = (w, 1. - u) }
                    if let Some([x, y, rw, rh]) = p.rect {
                        u = (x as f32 + u * rw as f32) / s.width.max(1) as f32;
                        w = (y as f32 + w * rh as f32) / s.height.max(1) as f32;
                    }
                    (q[3], q[4]) = (u, w);
                }
            }
        }
        let mut out = Shape { pieces: v, ..Default::default() };
        for i in 0..self.lifts.len() {
            let mine: Vec<&Vec<f32>> = self.pieces.iter().zip(&out.pieces).filter(|x| x.0.lift == i as i32).map(|x| x.1).collect();
            out.centers.push(center(&mine.iter().flat_map(|v| v.iter().copied()).collect::<Vec<_>>()));
            // 朝上的面，只被一個三角形用到的邊就是外框
            let mut edges: HashMap<[[i32; 3]; 2], (V3, V3, u32)> = HashMap::new();
            for t in mine.iter().flat_map(|v| v.chunks_exact(15)) {
                let p = [pos(t), pos(&t[5..]), pos(&t[10..])];
                if norm(cross(sub(p[1], p[0]), sub(p[2], p[0])))[1].abs() < 0.9 { continue }
                for k in 0..3 {
                    let (a, b) = (p[k], p[(k + 1) % 3]);
                    let key = |p: V3| p.map(|x| (x * 50.).round() as i32); // 2 公分內視為同一點
                    let mut e = [key(a), key(b)];
                    e.sort();
                    if e[0] != e[1] { edges.entry(e).or_insert((a, b, 0)).2 += 1 }
                }
            }
            out.outlines.push(edges.into_values().filter(|e| e.2 == 1).flat_map(|e| [e.0, e.1]).collect());
        }
        out
    }

    /// 依機關位置移動後的每個零件，以及升起後露出的台身
    pub fn pose(&self, shape: &Shape, h: &[f32]) -> (Vec<Vec<f32>>, Vec<f32>) {
        let mut out = shape.pieces.clone();
        for (p, v) in self.pieces.iter().zip(&mut out) {
            let i = p.lift as usize;
            let (Some(l), Some(&h)) = (self.lifts.get(i), h.get(i)) else { continue };
            if h == 0. { continue }
            let (c, (sn, cs)) = (shape.centers[i], h.to_radians().sin_cos());
            for q in v.chunks_exact_mut(5) {
                match l.kind {
                    Move::Up => q[1] += h,
                    Move::X => q[0] += h,
                    Move::Z => q[2] += h,
                    Move::Spin => { let (x, z) = (q[0] - c[0], q[2] - c[2]); q[0] = c[0] + x * cs + z * sn; q[2] = c[2] + z * cs - x * sn }
                }
            }
        }
        let mut body = vec![];
        for ((l, &h), (o, c)) in self.lifts.iter().zip(h).zip(shape.outlines.iter().zip(&shape.centers)) {
            if h <= 0. || l.kind != Move::Up || !l.body { continue }
            // 略往內縮，避免與立屏重疊閃爍
            let p = |p: V3, up: f32| [p[0] + (c[0] - p[0]) * 0.02, p[1] + up, p[2] + (c[2] - p[2]) * 0.02, 0., 0.];
            for e in o.chunks_exact(2) {
                let (a, b, h) = (e[0], e[1], h - 0.02);
                body.extend([p(a, 0.), p(b, 0.), p(b, h), p(a, 0.), p(b, h), p(a, h)].concat());
            }
        }
        (out, body)
    }

    /// 合併成每面螢幕一份三角形，佈景併入台身
    pub fn merge(&self, pieces: &[Vec<f32>], mut body: Vec<f32>) -> (Vec<Vec<f32>>, Vec<f32>) {
        let mut out = vec![vec![]; self.screens.len()];
        for (p, v) in self.pieces.iter().zip(pieces) {
            if let Some(o) = out.get_mut(p.screen as usize) { o.extend(v) } else if p.show { body.extend(v) }
        }
        (out, body)
    }

    /// 沒有自訂視角時，依舞台大小產生
    pub fn views(&self, shape: &Shape) -> Vec<View> {
        if !self.views.is_empty() { return self.views.clone() }
        let used: Vec<f32> = self.pieces.iter().zip(&shape.pieces).filter(|x| x.0.screen >= 0).flat_map(|x| x.1.iter().copied()).collect();
        let used = if used.is_empty() { shape.pieces.concat() } else { used };
        let (at, r) = around(&used);
        [("正面", 0., 10.), ("斜側", 38., 22.), ("側面", 85., 8.), ("俯視", 0., 89.)].map(|(n, yaw, pitch)| View { name: n.into(), yaw, pitch, dist: r, at }).to_vec()
    }

    /// 檔名中的螢幕名稱與尺寸一起判斷，回傳螢幕序號。
    pub fn match_clip(&self, c: &Clip) -> Option<usize> {
        let stem = c.path.file_stem()?.to_string_lossy().to_lowercase();
        let tidy = |s: &str| format!("_{}_", s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect::<String>());
        let norm = tidy(&stem);
        // 名稱比對分數 = 別名長度，讓 bridge_e 優先於 bridge
        let score = |s: &Screen| s.aliases.iter().filter(|a| !a.is_empty() && norm.contains(&tidy(a))).map(|a| a.len()).max().unwrap_or(0);
        let same: Vec<usize> = (0..self.screens.len()).filter(|&i| self.screens[i].fits(c)).collect();
        if same.len() == 1 { return Some(same[0]) }
        let pool: Vec<usize> = if same.is_empty() { (0..self.screens.len()).collect() } else { same };
        if let Some(k) = pool.iter().copied().filter(|&i| score(&self.screens[i]) > 0).max_by_key(|&i| score(&self.screens[i])) { return Some(k) }
        // 叫法不同（bridge_3、qiao-3）但尺寸相同時，看共同的字或編號；檔名第一段是歌曲編號，不算
        let words: std::collections::HashSet<String> = crate::auto::tokens(stem.split_once('_').map_or("", |x| x.1)).into_iter().collect();
        let share = |i: usize| crate::auto::tokens(&self.screens[i].aliases.join(" ")).into_iter().collect::<std::collections::HashSet<_>>().intersection(&words).count();
        let best = pool.iter().map(|&i| share(i)).max().filter(|&n| n > 0 && self.screens[pool[0]].fits(c))?;
        let mut top = pool.into_iter().filter(|&i| share(i) == best);
        top.next().filter(|_| top.next().is_none())
    }

    /// 刪掉一面螢幕；零件留著，變成未使用
    pub fn drop_screen(&mut self, k: usize) {
        self.screens.remove(k);
        self.pieces.retain(|p| p.screen != k as i32 || p.size.is_none());
        for p in &mut self.pieces { if p.screen == k as i32 { p.screen = -1 } else if p.screen > k as i32 { p.screen -= 1 } }
    }
    pub fn drop_lift(&mut self, k: usize) {
        self.lifts.remove(k);
        for p in &mut self.pieces { if p.lift == k as i32 { p.lift = -1 } else if p.lift > k as i32 { p.lift -= 1 } }
    }
}

/// 零件名稱裡的像素尺寸，例如 main_6614x4352
pub fn pixels(name: &str) -> Option<(u32, u32)> {
    let b: Vec<char> = name.chars().collect();
    (1..b.len()).filter(|&i| matches!(b[i], 'x' | 'X' | '×' | '*')).find_map(|i| {
        let a: String = b[..i].iter().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
        let c: String = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).collect();
        Some((a.parse().ok()?, c.parse().ok()?)).filter(|&(a, c): &(u32, u32)| (32..=32768).contains(&a) && (32..=32768).contains(&c))
    })
}

/// 讀 FBX／OBJ，每個物件一個零件；座標換成公尺、Y 向上
pub fn import(path: &Path) -> Res<Vec<Piece>> {
    let e = |e: ufbx::Error| format!("無法讀取模型：{}", e.description);
    let opts = ufbx::LoadOpts {
        target_axes: ufbx::axes_right_handed_y_up(),
        target_unit_meters: 1.,
        obj_axes: ufbx::axes_right_handed_y_up(),
        obj_unit_meters: 1.,
        ignore_animation: true,
        ignore_embedded: true,
        ..Default::default()
    };
    // 自己讀檔，路徑含中文時才不會出錯
    let data = std::fs::read(path).map_err(|e| format!("無法讀取模型：{e}"))?;
    let scene = ufbx::load_memory(&data, opts).map_err(e)?;
    let mut out = vec![];
    for n in &scene.nodes {
        let Some(m) = &n.mesh else { continue };
        let mapped = m.vertex_uv.exists;
        let mut idx = vec![0u32; m.max_face_triangles * 3];
        let r = |x: f64| ((x * 1e4).round() / 1e4) as f32;
        let mut v = vec![];
        for &f in &m.faces {
            let k = ufbx::triangulate_face(&mut idx, m, f) as usize * 3;
            for &i in &idx[..k] {
                let p = ufbx::transform_position(&n.geometry_to_world, m.vertex_position[i as usize]);
                let uv = if mapped { let t = m.vertex_uv[i as usize]; [r(t.x), r(1. - t.y)] } else { [0.; 2] };
                v.extend([r(p.x), r(p.y), r(p.z), uv[0], uv[1]]);
            }
        }
        // 貼圖座標全擠在一起等於沒有
        let span = |k: usize| v.iter().skip(k).step_by(5).fold((f32::MAX, f32::MIN), |a, &x| (a.0.min(x), a.1.max(x)));
        let mapped = mapped && [3, 4].iter().all(|&k| { let s = span(k); s.1 - s.0 > 0.01 });
        if v.is_empty() || !v.iter().all(|x: &f32| x.is_finite()) { continue }
        let name = if n.element.name.is_empty() { format!("零件 {}", out.len() + 1) } else { n.element.name.to_string() };
        out.push(Piece { name, mapped, vertices: v, ..Default::default() });
    }
    if out.is_empty() { return Err("模型裡沒有任何物件".into()) }
    // OBJ 沒有寫單位：整座舞台大到不合理時，當成公分或公釐
    let big = (0..3).map(|k| { let s = out.iter().flat_map(|p| p.vertices.iter().skip(k).step_by(5)).fold((f32::MAX, f32::MIN), |a, &x| (a.0.min(x), a.1.max(x))); s.1 - s.0 }).fold(0., f32::max);
    let k = if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("obj")) || big < 300. { 1. } else if big < 30_000. { 0.01 } else { 0.001 };
    if k != 1. { for q in out.iter_mut().flat_map(|p| p.vertices.chunks_exact_mut(5)) { for x in &mut q[..3] { *x *= k } } }
    Ok(out)
}

/// 檔名開頭的曲目編號（S01…），用來把同一資料夾的多首歌分開。
pub fn song_of(path: &Path) -> String {
    let s = path.file_stem().unwrap_or_default().to_string_lossy().to_uppercase();
    let t: String = s.chars().take_while(|c| c.is_alphanumeric()).collect();
    if t.len() > 1 && t.starts_with('S') && t[1..].chars().all(|c| c.is_ascii_digit()) { t } else { String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(w: u32, h: u32) -> Screen { Screen { name: "a".into(), width: w, height: h, ..Default::default() } }

    /// 找出離某個空間位置最近的頂點的貼圖座標
    fn uv(v: &[f32], p: V3) -> [f32; 2] {
        let d = |q: &[f32]| { let e = sub(pos(q), p); dot(e, e) };
        let q = v.chunks_exact(5).min_by(|a, b| d(a).total_cmp(&d(b))).unwrap();
        [q[3], q[4]]
    }
    fn facing(v: &[f32]) -> V3 { norm(cross(sub(pos(&v[5..]), pos(v)), sub(pos(&v[10..]), pos(v)))) }
    fn near(a: &[f32], b: &[f32]) { assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4), "{a:?} {b:?}") }

    #[test]
    fn mapping_and_moves() {
        let mut s = Stage { fps: 30., screens: vec![screen(400, 200)], ..Default::default() };
        s.pieces.push(Piece { screen: 0, lift: 0, ..Piece::rectangle("p".into(), 4., 2.) });
        s.lifts.push(Lift { name: "l".into(), group: "g".into(), min: -90., max: 90., kind: Move::Spin, body: true });
        let g = |s: &Stage| s.shape().pieces[0].clone();
        let v = g(&s);
        near(&facing(&v), &[0., 0., 1.]); // 面向觀眾
        near(&uv(&v, [-2., 2., 0.]), &[0., 0.]);
        s.screens[0].planar = true; // 投影結果與內建座標一致
        near(&uv(&g(&s), [2., 0., 0.]), &[1., 1.]);
        near(&facing(&g(&s)), &[0., 0., 1.]);
        s.screens[0].mirror = true;
        near(&uv(&g(&s), [-2., 2., 0.]), &[1., 0.]);
        near(&facing(&g(&s)), &[0., 0., 1.]);
        s.screens[0].mirror = false;
        s.screens[0].back = true; // 從背後看是正字：觀眾右手邊變成影片左邊
        near(&uv(&g(&s), [2., 2., 0.]), &[0., 0.]);
        near(&facing(&g(&s)), &[0., 0., -1.]);
        s.screens[0].back = false;
        s.screens[0].turn = 1; // 影片順時針轉 90 度：影片左下角到了左上
        near(&uv(&g(&s), [-2., 2., 0.]), &[0., 1.]);
        s.screens[0].turn = 0;
        s.pieces[0].rect = Some([100, 50, 200, 100]);
        near(&uv(&g(&s), [-2., 2., 0.]), &[0.25, 0.25]);
        let sh = s.shape();
        let v = &s.pose(&sh, &[90.]).0[0];
        near(&facing(v), &[1., 0., 0.]);
        s.lifts[0].kind = Move::Up;
        let v = &s.pose(&sh, &[1.5]).0[0];
        near(&center(v), &[0., 2.5, 0.]);
        s.pieces[0].pitch = 90.; // 仰成地面：上緣到後方
        s.pieces[0].at = [0.; 3];
        let sh = s.shape();
        near(&facing(&sh.pieces[0]), &[0., 1., 0.]);
        near(&uv(&sh.pieces[0], [-2., 0., -1.]), &[0.25, 0.25]);
        assert_eq!(sh.outlines[0].len(), 8); // 四邊，不含對角線
        assert_eq!(s.pose(&sh, &[1.]).1.len(), 4 * 6 * 5);
    }

    #[test]
    fn deletes_and_names() {
        let mut s = Stage { fps: 30., screens: vec![screen(4, 4), screen(8, 8)], ..Default::default() };
        s.pieces = vec![Piece { screen: 0, ..Default::default() }, Piece { screen: 1, ..Default::default() }, Piece { screen: 0, ..Piece::rectangle("r".into(), 1., 1.) }];
        s.drop_screen(0);
        assert_eq!(s.pieces.iter().map(|p| p.screen).collect::<Vec<_>>(), [-1, 0]);
        assert_eq!(pixels("main_6614x4352"), Some((6614, 4352)));
        assert_eq!(pixels("box2_v3"), None);
        assert_eq!(pixels("斜屏1920×1080 a"), Some((1920, 1080)));
        let p = std::env::temp_dir().join(format!("hap-stage-{}.obj", std::process::id()));
        std::fs::write(&p, "o LED_200x100\nv 0 0 0\nv 2 0 0\nv 2 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nf 1/1 2/2 3/3 4/4\n").unwrap();
        let v = import(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!((v.len(), v[0].name.as_str(), v[0].mapped, v[0].vertices.len()), (1, "LED_200x100", true, 30));
        near(&uv(&v[0].vertices, [0., 1., 0.]), &[0., 0.]);
    }
}
