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
}

#[derive(Deserialize, Clone)]
pub struct Stage { pub fps: f64, pub screens: Vec<Screen> }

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
        if s.screens.is_empty() || !(s.fps > 0.) || s.screens.iter().any(|x| x.vertices.len() % 15 != 0 || x.width == 0 || x.height == 0) {
            return Err("舞台檔內容有誤".into());
        }
        Ok(s)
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
