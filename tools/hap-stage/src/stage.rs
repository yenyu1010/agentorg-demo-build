//! 舞台描述檔與檔名比對。
use crate::hap::{Clip, Res};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize, Clone)]
pub struct Screen {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub aliases: Vec<String>,
    pub vertices: Vec<f32>, // x,y,z,u,v；公尺；v 由上往下
    #[serde(default)]
    pub parts: Vec<i32>, // 每個三角形屬於哪座升降台；-1 固定不動
}

#[derive(Deserialize, Clone)]
pub struct Lift {
    pub name: String,
    pub group: String,
    pub max: f32,          // 最高升幾公尺
    pub base: f32,         // 平台面高度
    pub outline: Vec<f32>, // 台身外框線段 x,z,x,z
}

#[derive(Deserialize, Clone)]
pub struct Stage { pub fps: f64, pub screens: Vec<Screen>, #[serde(default)] pub lifts: Vec<Lift> }

impl Screen {
    /// HAP 以 4 像素為單位，有些工具會把尺寸補到 4 的倍數，也視為相符
    pub fn fits(&self, c: &Clip) -> bool {
        let up = |a: u32, b: u32| a == b || a == b.next_multiple_of(4);
        up(c.width, self.width) && up(c.height, self.height)
    }
}

impl Stage {
    pub fn load(path: &Path) -> Res<Stage> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("無法讀取舞台檔：{e}"))?;
        let s: Stage = serde_json::from_str(&s).map_err(|e| format!("舞台檔格式錯誤：{e}"))?;
        if s.screens.is_empty() || !(s.fps > 0.) || s.screens.iter().any(|x| x.vertices.len() % 15 != 0 || !(x.parts.is_empty() || x.parts.len() == x.vertices.len() / 15) || x.parts.iter().any(|&p| p >= s.lifts.len() as i32) || x.width == 0 || x.height == 0) {
            return Err("舞台檔內容有誤".into());
        }
        Ok(s)
    }

    /// 依升降高度算出每面螢幕的位置，以及升起後露出的台身（三角形）
    pub fn pose(&self, h: &[f32]) -> (Vec<Screen>, Vec<f32>) {
        let mut out = self.screens.clone();
        for s in &mut out {
            for (t, &p) in s.vertices.chunks_exact_mut(15).zip(&s.parts) {
                if p >= 0 { for y in [1, 6, 11] { t[y] += h[p as usize] } }
            }
        }
        let mut body = vec![];
        for (l, &h) in self.lifts.iter().zip(h) {
            if h <= 0. { continue }
            let n = (l.outline.len() / 2).max(1) as f32;
            let c = [0, 1].map(|k| l.outline.iter().skip(k).step_by(2).sum::<f32>() / n);
            // 略往內縮，避免與立屏重疊閃爍
            let p = |x: f32, z: f32, y: f32| [x + (c[0] - x) * 0.02, y, z + (c[1] - z) * 0.02, 0., 0.];
            for e in l.outline.chunks_exact(4) {
                let (a, b, y) = (l.base, l.base + h - 0.02, |k: usize, y| p(e[k], e[k + 1], y));
                body.extend([y(0, a), y(2, a), y(2, b), y(0, a), y(2, b), y(0, b)].concat());
            }
        }
        (out, body)
    }

    /// 檔名中的螢幕名稱與尺寸一起判斷，回傳螢幕序號。
    pub fn match_clip(&self, c: &Clip) -> Option<usize> {
        let stem = c.path.file_stem()?.to_string_lossy().to_lowercase();
        let norm: String = stem.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
        let norm = format!("_{norm}_");
        // 名稱比對分數 = 別名長度，讓 bridge_e 優先於 bridge
        let score = |s: &Screen| s.aliases.iter().filter(|a| norm.contains(&format!("_{a}_"))).map(|a| a.len()).max().unwrap_or(0);
        let same: Vec<usize> = (0..self.screens.len()).filter(|&i| self.screens[i].fits(c)).collect();
        if same.len() == 1 { return Some(same[0]) }
        let pool: Vec<usize> = if same.is_empty() { (0..self.screens.len()).collect() } else { same };
        pool.into_iter().filter(|&i| score(&self.screens[i]) > 0).max_by_key(|&i| score(&self.screens[i]))
    }
}

/// 檔名開頭的曲目編號（S01…），用來把同一資料夾的多首歌分開。
pub fn song_of(path: &Path) -> String {
    let s = path.file_stem().unwrap_or_default().to_string_lossy().to_uppercase();
    let t: String = s.chars().take_while(|c| c.is_alphanumeric()).collect();
    if t.len() > 1 && t.starts_with('S') && t[1..].chars().all(|c| c.is_ascii_digit()) { t } else { String::new() }
}
