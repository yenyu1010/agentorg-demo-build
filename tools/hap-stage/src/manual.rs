//! 讀媒體製作說明書（PDF）：屏名、每面屏的用途、升降高度、尺寸與格數。只讀文字，不連網路。
use crate::auto::tokens;
use crate::hap::Res;
use pdf_extract::{output_doc, Document, MediaBox, OutputDev, OutputError, Transform};
use std::path::Path;

/// 屏的用途，決定要放在模型的哪一種面上
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role { Wall, Lift, Floor }

#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    pub names: Vec<String>, // 展開後的屏名：LIFT（A/B） -> LIFT-A、LIFT-B
    pub note: String,
    pub role: Option<Role>,
    pub max: Option<f32>,   // 最高升到幾公尺
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Manual { pub entries: Vec<Entry>, pub sizes: Vec<(u32, u32)>, pub fps: Option<f64> }

pub fn is_pdf(p: &Path) -> bool { p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) }

/// 收集每個字的位置，再依高度排成一列一列；同一列的屏名和說明才會在一起
#[derive(Default)]
struct Rows { page: Vec<(f64, f64, f64, f64, String)>, out: Vec<String> }

impl OutputDev for Rows {
    fn begin_page(&mut self, _: u32, _: &MediaBox, _: Option<(f64, f64, f64, f64)>) -> Result<(), OutputError> { self.page.clear(); Ok(()) }
    fn end_page(&mut self) -> Result<(), OutputError> {
        let mut c = std::mem::take(&mut self.page);
        c.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut rows: Vec<Vec<(f64, f64, f64, f64, String)>> = vec![];
        for q in c {
            match rows.last_mut() { Some(r) if (r[0].1 - q.1).abs() < r[0].3.max(q.3) * 0.4 => r.push(q), _ => rows.push(vec![q]) }
        }
        for mut r in rows {
            r.sort_by(|a, b| a.0.total_cmp(&b.0));
            let (mut s, mut end) = (String::new(), f64::MAX);
            for (x, _, w, size, t) in r {
                if x > end + size * 0.25 { s.push(' ') }
                s += &t;
                end = x + w;
            }
            if !s.trim().is_empty() { self.out.push(s.trim().into()) }
        }
        self.out.push(String::new());
        Ok(())
    }
    fn output_character(&mut self, m: &Transform, width: f64, _: f64, font: f64, c: &str) -> Result<(), OutputError> {
        let size = font * (m.m21 * m.m21 + m.m22 * m.m22).sqrt();
        if size.is_finite() && size > 0. { self.page.push((m.m31, m.m32, width * font * (m.m11 * m.m11 + m.m12 * m.m12).sqrt(), size, c.into())) }
        Ok(())
    }
    fn begin_word(&mut self) -> Result<(), OutputError> { Ok(()) }
    fn end_word(&mut self) -> Result<(), OutputError> { Ok(()) }
    fn end_line(&mut self) -> Result<(), OutputError> { Ok(()) }
}

pub fn text(p: &Path) -> Res<Vec<String>> {
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let b = std::fs::read(p).map_err(|e| format!("{name}：無法讀取：{e}"))?;
    // 有些 PDF 的字型會讓解析中斷，已讀到的頁還是可以用
    let mut r = Rows::default();
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Document::load_mem(&b).map_err(|e| e.to_string()).and_then(|d| output_doc(&d, &mut r).map_err(|e| e.to_string()))));
    if r.out.iter().all(|s| s.is_empty()) { return Err(format!("{name}：讀不到文字{}", match done { Ok(Err(e)) => format!("（{e}）"), _ => String::new() })) }
    Ok(r.out)
}

pub fn role(s: &str) -> Option<Role> {
    let s = s.to_lowercase();
    let has = |k: &[&str]| k.iter().any(|k| s.contains(k));
    let word = |k: &[&str]| tokens(&s).iter().any(|t| k.contains(&t.as_str()));
    if has(&["升降", "昇降"]) || word(&["lift", "lifts", "riser"]) { Some(Role::Lift) }
        else if has(&["地屏", "地板", "地面"]) || word(&["floor"]) { Some(Role::Floor) }
        else if has(&["主屏", "立屏", "側屏", "斜屏", "角屏", "弧屏", "曲", "轉角", "開框", "背景屏", "大屏"]) || word(&["pgm", "main", "led", "wing", "arc", "wall", "center", "side", "imag"]) { Some(Role::Wall) }
        else { None }
}

/// 「最高升至2米」
fn metres(s: &str) -> Option<f32> {
    let s: Vec<char> = s.chars().collect();
    let i = s.windows(2).position(|w| w == ['最', '高'])?;
    let d: String = s[i..].iter().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || **c == '.').collect();
    let unit = s[i..].iter().skip_while(|c| !c.is_ascii_digit()).find(|c| !c.is_ascii_digit() && **c != '.' && !c.is_whitespace())?;
    d.parse().ok().filter(|m| ['米', '公', 'm', 'M'].contains(unit) && (0.1..=20.).contains(m))
}

/// 「LIFT（L/M/R）」 -> LIFT-L、LIFT-M、LIFT-R；「梯 1-6（T1-6）」 -> T1…T6
fn expand(s: &str) -> Vec<String> {
    let s = s.replace('（', "(").replace('）', ")");
    let (base, inner) = match s.split_once('(') { Some((a, b)) => (a.trim(), b.split(')').next().unwrap_or("").trim()), None => (s.trim(), "") };
    let range = |t: &str| -> Option<Vec<String>> {
        let (a, b) = t.split_once(['-', '~', '～'])?;
        let head: String = a.chars().take_while(|c| !c.is_ascii_digit()).collect();
        let (x, y): (u32, u32) = (a[head.len()..].trim().parse().ok()?, b.trim().parse().ok()?);
        (x < y && y < 100).then(|| (x..=y).map(|n| format!("{}{n}", head.trim())).collect())
    };
    let parts: Vec<&str> = inner.split('/').map(str::trim).filter(|x| !x.is_empty()).collect();
    if let Some(r) = range(base).filter(|_| base.is_ascii()) { return r }
    if let Some(r) = range(inner) { return r }
    if parts.len() > 1 && parts.iter().all(|p| p.chars().count() <= 2) { return parts.iter().map(|p| format!("{base}-{p}")).collect() }
    let mut v: Vec<String> = base.split(['&', '＆', '、']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
    v.extend(parts.iter().filter(|p| p.is_ascii() && !p.contains(' ')).map(|p| p.to_string()));
    v
}

pub fn parse(rows: &[String]) -> Manual {
    let mut m = Manual::default();
    let mut open = false;
    for (i, row) in rows.iter().enumerate() {
        let low = row.to_lowercase();
        // 尺寸：只收大尺寸，圖上的小字不算
        let mut rest: String = low.replace(['×', '*'], "x").split_whitespace().collect::<Vec<_>>().join("");
        while let Some((a, b)) = crate::stage::pixels(&rest) {
            if a >= 1000 && b >= 500 && !m.sizes.contains(&(a, b)) { m.sizes.push((a, b)) }
            rest = rest.replacen(&format!("{a}x{b}"), "", 1);
        }
        // 「FPS：」後面，或下一行的數字
        if m.fps.is_none() && (low.contains("fps") || low.contains("frame rate")) {
            let after = |s: &str| s.split(|c: char| !(c.is_ascii_digit() || c == '.')).filter_map(|t| t.parse::<f64>().ok()).find(|n| (12.0..=120.).contains(n));
            m.fps = after(low.split_once("fps").or(low.split_once("frame rate")).unwrap().1).or_else(|| rows[i + 1..].iter().take(2).find_map(|r| after(r)));
        }
        let Some((name, note)) = row.split_once(['：', ':']) else {
            // 說明換行的下半段
            if open && !row.is_empty() && !low.contains("copyright") && !row.contains('|') { if let Some(e) = m.entries.last_mut() { e.note += row.trim(); e.max = e.max.or(metres(&e.note)) } }
            open = false;
            continue
        };
        open = false;
        let (name, note) = (name.trim(), note.trim());
        if name.chars().count() > 30 || name.contains("Version") || crate::stage::pixels(note.replace(' ', "").as_str()).is_some() { continue }
        let Some(r) = role(note).or_else(|| if note.contains('屏') { role(name) } else { None }).map(Some).or(note.contains('屏').then_some(None)) else { continue };
        let names = expand(name);
        if names.is_empty() { continue }
        open = true;
        if m.entries.iter().any(|e| e.names == names) { open = false; continue }
        m.entries.push(Entry { names, note: note.into(), role: r, max: metres(note) });
    }
    m
}

impl Manual {
    /// 圖上認出來的屏名，對到說明書的正式名稱；認錯一個字也沒關係
    pub fn find(&self, name: &str) -> Option<(&Entry, &str)> {
        let tidy = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<Vec<char>>();
        let n = tidy(name);
        let all = || self.entries.iter().flat_map(|e| e.names.iter().map(move |x| (e, x.as_str())));
        if let Some(e) = all().find(|e| tidy(e.1) == n) { return Some(e) }
        if n.len() < 4 { return None }
        // 最後一個字分左右、分編號，必須一樣
        let mut near = all().filter(|e| { let t = tidy(e.1); t.last() == n.last() && t.len().abs_diff(n.len()) <= 1 && distance(&t, &n) <= 1 + (n.len() > 4) as usize });
        near.next().filter(|_| near.next().is_none())
    }
}

fn distance(a: &[char], b: &[char]) -> usize {
    let mut d: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut last = d[0];
        d[0] = i;
        for j in 1..=b.len() { let t = d[j]; d[j] = (last + (a[i - 1] != b[j - 1]) as usize).min(t + 1).min(d[j - 1] + 1); last = t }
    }
    d[b.len()]
}

pub fn load(p: &Path) -> Res<Manual> { Ok(parse(&text(p)?)) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn understands_a_manual() {
        let rows: Vec<String> = ["Full Version ：9000 x 3000 (px)", "PGM（L/R）： 左右側屏", "ARC（L/R）： 弧屏", "LIFT（L/M/R）： 升降台", "LIFT（A/B）： 升降台（含側面）", "FLOOR ： 地屏",
            "梯 1-6（T1-6）： 升降台。其餘最高", "可升至2米。（含立面屏）", "Copyright", "FPS：", "• 30", "輸出檔案格式為：H.264"].iter().map(|s| s.to_string()).collect();
        let m = parse(&rows);
        assert_eq!((m.fps, m.sizes.clone()), (Some(30.), vec![(9000, 3000)]));
        assert_eq!(m.entries.iter().map(|e| (e.names.len(), e.role)).collect::<Vec<_>>(), [(2, Some(Role::Wall)), (2, Some(Role::Wall)), (3, Some(Role::Lift)), (2, Some(Role::Lift)), (1, Some(Role::Floor)), (6, Some(Role::Lift))]);
        assert_eq!(m.entries[5].max, Some(2.));
        assert_eq!(m.find("OUFT-B").map(|e| e.1), Some("LIFT-B")); // 認錯兩個字
        assert_eq!((m.find("LIFT-M").unwrap().0.note.as_str(), m.find("ARC-R").map(|e| e.1), m.find("3AQUA").map(|e| e.1)), ("升降台", Some("ARC-R"), None));
    }
}
