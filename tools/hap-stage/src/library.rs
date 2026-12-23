//! 已有順播檔的歌：記在順播檔資料夾的 songs.json，之後不必重新拖資料夾。
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Entry {
    pub id: String,         // 曲目編號，可能是空的
    pub title: String,
    #[serde(default)]
    pub show: String,       // 哪個場次；空的是舊紀錄
    pub dirs: Vec<PathBuf>, // 原始檔所在資料夾
    pub total: usize,       // 這首歌的影片數
    pub ready: usize,       // 其中有順播檔的
    pub files: Vec<String>, // 順播檔檔名
    #[serde(skip)]
    pub size: u64,
}

/// S01_歌名_LED_… -> 「S01 歌名」；沒有曲目編號時用資料夾名稱
pub fn title(id: &str, file: &Path) -> String {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    match stem.split('_').nth(1) {
        Some(n) if !id.is_empty() && !n.is_empty() => format!("{id} {n}"),
        _ if !id.is_empty() => id.into(),
        _ => file.parent().and_then(|d| d.file_name()).unwrap_or_default().to_string_lossy().into_owned(),
    }
}

/// 讀取清單；順播檔都不在了的歌不列出
pub fn load(dir: &Path) -> Vec<Entry> {
    let mut v: Vec<Entry> = std::fs::read_to_string(dir.join("songs.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    for e in &mut v {
        // 只認單純的 .hsp 檔名，刪除時才不會動到別的檔案
        e.files.retain(|f| Path::new(f).components().count() == 1 && f.ends_with(".hsp") && dir.join(f).is_file());
        e.size = e.files.iter().filter_map(|f| std::fs::metadata(dir.join(f)).ok()).map(|m| m.len()).sum();
    }
    v.retain(|e| !e.files.is_empty());
    v
}

fn save(dir: &Path, v: &[Entry]) -> std::io::Result<()> {
    let tmp = dir.join("songs.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)?)?;
    std::fs::rename(tmp, dir.join("songs.json"))
}

/// 加入或更新一首歌
pub fn put(dir: &Path, mut new: Entry) -> std::io::Result<()> {
    let mut v = load(dir);
    if let Some(i) = v.iter().position(|e| e.id == new.id && e.dirs == new.dirs) {
        // 影片重新輸出後，舊的順播檔仍算在這首歌，刪除時才會一起清掉
        for f in v.remove(i).files { if !new.files.contains(&f) { new.files.push(f) } }
    }
    v.push(new);
    v.sort_by(|a, b| (&a.title, &a.dirs).cmp(&(&b.title, &b.dirs)));
    save(dir, &v)
}

/// 場次改名時，歌單跟著改
pub fn rename(dir: &Path, old: &str, new: &str) -> std::io::Result<()> {
    let mut v = load(dir);
    for e in v.iter_mut().filter(|e| e.show == old) { e.show = new.into() }
    if v.is_empty() { Ok(()) } else { save(dir, &v) }
}

/// 刪除一首歌的順播檔；其他歌也在用的保留
pub fn remove(dir: &Path, gone: &Entry) -> std::io::Result<()> {
    let mut v = load(dir);
    v.retain(|e| !(e.id == gone.id && e.dirs == gone.dirs));
    for f in &gone.files {
        if !v.iter().any(|e| e.files.contains(f)) { std::fs::remove_file(dir.join(f))? }
    }
    save(dir, &v)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_updates_and_removes() {
        let d = std::env::temp_dir().join(format!("hap-stage-lib-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for f in ["a.hsp", "b.hsp", "c.hsp", "keep.txt"] { std::fs::write(d.join(f), "1234").unwrap() }
        let e = |id: &str, files: &[&str]| Entry { id: id.into(), title: id.into(), show: String::new(), dirs: vec!["x".into()], total: 2, ready: files.len(), files: files.iter().map(|s| s.to_string()).collect(), size: 0 };
        put(&d, e("S02", &["c.hsp", "a.hsp"])).unwrap();
        put(&d, e("S01", &["a.hsp"])).unwrap();
        put(&d, e("S01", &["b.hsp", "../keep.txt", "keep.txt"])).unwrap(); // 重新輸出
        let v = load(&d);
        assert_eq!(v.iter().map(|e| (e.id.as_str(), e.files.len(), e.size)).collect::<Vec<_>>(), [("S01", 2, 8), ("S02", 2, 8)]);
        remove(&d, &v[0]).unwrap();
        assert!(d.join("a.hsp").exists() && !d.join("b.hsp").exists() && d.join("keep.txt").exists());
        assert_eq!(load(&d).len(), 1);
        remove(&d, &load(&d)[0]).unwrap();
        assert!(load(&d).is_empty() && !d.join("c.hsp").exists());
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(title("S01", Path::new("/k/S01_歌名_LED_0901_V1.mov")), "S01 歌名");
        assert_eq!(title("", Path::new("/某首歌/Main.mov")), "某首歌");
    }
}
