//! 整首檢查：缺格、損壞、黑畫面、重複格、靜止。
use crate::hap::{darkness, decode, read_at, Clip, MISSING};
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub struct Issue {
    pub clip: usize,
    pub error: bool,
    pub kind: &'static str,
    pub start: usize,
    pub end: usize,
    pub note: String,
}

#[derive(Clone, Copy, Default)]
struct Stat { hash: u64, black: bool, luma: f32, broken: bool }
/// None 表示沒有可檢查的聲音
type Loud = Option<f32>;

#[derive(Default)]
pub struct Progress { pub done: AtomicUsize, pub total: AtomicUsize, pub stop: AtomicBool, pub result: Mutex<Option<Vec<Issue>>> }

pub fn start(clips: Vec<Arc<Clip>>, threads: usize, wake: impl Fn() + Send + 'static) -> Arc<Progress> {
    let p = Arc::new(Progress::default());
    p.total.store(clips.iter().map(|c| c.samples.len()).sum(), Relaxed);
    let q = p.clone();
    std::thread::spawn(move || {
        let stats: Vec<Vec<Stat>> = clips.iter().map(|c| scan(c, threads, &q, &wake)).collect();
        if !q.stop.load(Relaxed) {
            let loud: Vec<Loud> = clips.iter().map(|c| crate::sound::load(c).ok().map(|t| crate::sound::peak(&t))).collect();
            *q.result.lock().unwrap() = Some(judge(&clips, &stats, &loud));
        }
        wake();
    });
    p
}

fn scan(c: &Clip, threads: usize, p: &Progress, wake: &(impl Fn() + Send)) -> Vec<Stat> {
    let next = AtomicUsize::new(0);
    let out = Mutex::new(vec![Stat::default(); c.samples.len()]);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let (mut buf, mut spare) = (vec![], Vec::<Vec<u8>>::new());
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= c.samples.len() || p.stop.load(Relaxed) { return }
                    let (off, n) = c.samples[i];
                    buf.resize(n as usize, 0);
                    let mut st = Stat { broken: true, ..Default::default() };
                    if read_at(&c.file, &mut buf, off).is_ok() {
                        let mut h = DefaultHasher::new();
                        h.write(&buf);
                        st.hash = h.finish();
                        let take = |n| { let mut v = spare.pop().unwrap_or_default(); v.resize(n, 0); v };
                        if let Ok(planes) = decode(&buf, c.width, c.height, take) {
                            st.broken = false;
                            if let Some((r, l)) = darkness(&planes, 20) { st.black = r >= 0.995; st.luma = l } else { st.luma = 255. }
                            spare.extend(planes.into_iter().map(|p| p.1));
                        }
                    }
                    out.lock().unwrap()[i] = st;
                    p.done.fetch_add(1, Relaxed);
                }
            });
        }
        while next.load(Relaxed) < c.samples.len() && !p.stop.load(Relaxed) {
            wake();
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    out.into_inner().unwrap()
}

/// 連續符合條件的區段 [start, end]
fn runs(n: usize, f: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = vec![];
    for i in (0..n).filter(|&i| f(i)) {
        match out.last_mut() { Some(r) if r.1 + 1 == i => r.1 = i, _ => out.push((i, i)) }
    }
    out
}

fn judge(clips: &[Arc<Clip>], stats: &[Vec<Stat>], loud: &[Loud]) -> Vec<Issue> {
    let mut out = vec![];
    let get = |c: usize, f: usize| clips[c].frames.get(f).filter(|&&s| s != MISSING).map(|&s| stats[c][s as usize]);
    let black = |c: usize, f: usize| get(c, f).is_some_and(|s| s.black && !s.broken);
    for (ci, c) in clips.iter().enumerate() {
        let n = c.total();
        let mut list = vec![];
        let mut add = |error, kind, (start, end): (usize, usize), note: String| list.push(Issue { clip: ci, error, kind, start, end, note });
        if c.audio.is_none() { add(true, "沒有聲音", (0, n - 1), "檔案沒有可用的聲音軌".into()) }
        if loud[ci].is_some_and(|v| v < 0.001) { add(true, "靜音", (0, n - 1), "有聲音軌，但整段沒有聲音".into()) }
        let mut len: Vec<usize> = clips.iter().map(|c| c.total()).collect();
        len.sort();
        let common = *len.iter().max_by_key(|x| len.iter().filter(|y| y == x).count()).unwrap();
        if n != common { add(true, "格數不一致", (n - 1, n - 1), format!("共 {n} 格，多數為 {common} 格")) }
        for r in runs(n, |f| c.frames[f] == MISSING) {
            add(true, "缺格", r, format!("{} 格沒有影像資料", r.1 - r.0 + 1));
        }
        for r in runs(n, |f| get(ci, f).is_some_and(|s| s.broken)) {
            add(true, "影格損壞", r, "影格資料無法解碼".into());
        }
        for r in runs(n, |f| black(ci, f)) {
            let len = r.1 - r.0 + 1;
            let all = |f: usize| (0..clips.len()).all(|o| {
                let t = (f as f64 / c.fps * clips[o].fps + 1e-4) as usize;
                t >= clips[o].total() || black(o, t)
            });
            if len == n {
                add(false, "整支全黑", r, "請確認這個螢幕這首歌是否不使用".into());
            } else if r.0 == 0 || r.1 + 1 == n {
                add(false, if r.0 == 0 { "開頭黑" } else { "結尾黑" }, r, format!("{len} 格，請確認是否為淡入淡出"));
            } else if clips.len() > 1 && all(r.0) && all(r.1) {
                add(false, "全場同時黑", r, format!("{len} 格，可能是設計"));
            } else {
                let near = |f| get(ci, f).map_or(0., |s| s.luma);
                let fade = near(r.0 - 1).max(near(r.1 + 1)) < 40.;
                add(!fade, if fade { "漸暗到黑" } else { "黑畫面" }, r, format!("{len} 格{}", if fade { "，前後本來就暗，請確認" } else { "突然全黑" }));
            }
        }
        // 重複格：壓縮資料與前一格完全相同
        let dup = |f: usize| f > 0 && matches!((get(ci, f), get(ci, f - 1)), (Some(a), Some(b)) if a.hash == b.hash && !a.broken && !a.black);
        let half = (c.fps / 2.).round() as usize;
        let (short, long): (Vec<_>, Vec<_>) = runs(n, dup).into_iter().partition(|r| r.1 - r.0 < half);
        for r in long {
            add(false, "畫面靜止", r, format!("{} 格沒有變化，請確認是否為設計", r.1 - r.0 + 1));
        }
        let gaps: Vec<usize> = short.windows(2).map(|w| w[1].0 - w[0].0).collect();
        let mut sorted = gaps.clone();
        sorted.sort();
        let mid = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
        if short.len() >= 8 && mid <= 10 && gaps.iter().filter(|g| g.abs_diff(mid) <= 1).count() * 5 >= gaps.len() * 4 {
            add(false, "規律重複格", (short[0].0, short[short.len() - 1].1), format!("約每 {mid} 格重複一次，素材可能是低影格率"));
        } else {
            for r in short {
                let moving = !(r.0.saturating_sub(3)..r.0).any(dup) && !(r.1 + 1..r.1 + 4).any(dup);
                add(moving, "重複格", r, format!("{} 格與前一格完全相同，疑似算圖掉格", r.1 - r.0 + 1));
            }
        }
        // 同類問題太多時合併，避免洗版
        let mut kinds: Vec<&str> = list.iter().map(|i| i.kind).collect();
        kinds.sort();
        kinds.dedup();
        for k in kinds {
            let mut same: Vec<Issue> = list.extract_if(.., |i| i.kind == k).collect();
            if same.len() > 30 {
                let n = same.len();
                same.truncate(30);
                same[29].note = format!("這類問題共 {n} 處，只列出前 30 處");
            }
            out.extend(same);
        }
    }
    out.sort_by_key(|i| (!i.error, i.start, i.clip));
    out
}
