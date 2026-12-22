//! 13 支同步播放：所有螢幕都備妥同一格才一起換畫面。
use crate::hap::{decode, read_at, Clip, Tex};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

const LEAD: usize = 6;
type Pool = Arc<Mutex<Vec<Vec<u8>>>>;

pub struct Picture { pub planes: Vec<(Tex, Vec<u8>)>, pool: Pool }
impl Drop for Picture {
    fn drop(&mut self) {
        let mut p = self.pool.lock().unwrap();
        for (_, b) in self.planes.drain(..) {
            if p.len() < 64 { p.push(b) }
        }
    }
}

struct Job { slot: usize, sample: u32, clip: Arc<Clip> }
struct Queue { jobs: Mutex<Option<VecDeque<Job>>>, bell: Condvar }
type Done = (usize, u32, Result<Arc<Picture>, String>);

pub struct Slot {
    pub clip: Arc<Clip>,
    pub visible: bool,
    pub state: &'static str,
    ready: HashMap<u32, Result<Arc<Picture>, String>>,
    pending: HashSet<u32>,
    current: Option<u32>,
}

pub struct Player {
    pub slots: Vec<Slot>,
    pub fps: f64,
    pub total: usize,
    pub stride: usize,
    pub playing: bool,
    pub shown: Option<usize>,
    pub target: usize,
    pub skipped: usize,  // 播放器來不及而略過的格數（不是檔案的問題）
    pub moved: bool,     // 使用者跳到別處或開始播放
    pub stalled: bool,   // 正在等硬碟或解壓
    clock: f64,
    moved_shown: bool, // 跳轉後的第一格不算掉格
    queue: Arc<Queue>,
    done: Receiver<Done>,
}

impl Drop for Player {
    fn drop(&mut self) {
        *self.queue.jobs.lock().unwrap() = None;
        self.queue.bell.notify_all();
    }
}

fn worker(q: Arc<Queue>, tx: Sender<Done>, pool: Pool, wake: Arc<dyn Fn() + Send + Sync>) {
    let mut buf = vec![];
    loop {
        let job = {
            let mut g = q.jobs.lock().unwrap();
            loop {
                match g.as_mut() {
                    None => return,
                    Some(j) => if let Some(job) = j.pop_front() { break job },
                }
                g = q.bell.wait(g).unwrap();
            }
        };
        let (c, (off, n)) = (&job.clip, job.clip.samples[job.sample as usize]);
        buf.resize(n as usize, 0);
        let r = read_at(&c.file, &mut buf, off).map_err(|e| format!("讀取失敗：{e}")).and_then(|_| {
            decode(&buf, c.width, c.height, |n| {
                let mut p = pool.lock().unwrap();
                // 優先挑大小相同的緩衝區，避免重新配置記憶體
                let i = p.iter().position(|b| b.len() == n);
                let v = i.map(|i| p.swap_remove(i));
                if v.is_none() && p.len() > 48 { p.pop(); }
                drop(p);
                v.unwrap_or_else(|| vec![0; n])
            })
        }).map(|planes| Arc::new(Picture { planes, pool: pool.clone() }));
        if tx.send((job.slot, job.sample, r)).is_err() { return }
        wake();
    }
}

impl Player {
    pub fn new(clips: Vec<Arc<Clip>>, fps: f64, threads: usize, wake: Arc<dyn Fn() + Send + Sync>) -> Player {
        let queue = Arc::new(Queue { jobs: Mutex::new(Some(VecDeque::new())), bell: Condvar::new() });
        let (tx, done) = channel();
        let pool = Pool::default();
        for _ in 0..threads {
            let (q, t, p, w) = (queue.clone(), tx.clone(), pool.clone(), wake.clone());
            std::thread::spawn(move || worker(q, t, p, w));
        }
        let total = clips.iter().map(|c| (c.total() as f64 / c.fps * fps - 1e-4).ceil() as usize).max().unwrap_or(0);
        let slots = clips.into_iter().map(|clip| Slot { clip, visible: true, state: "", ready: HashMap::new(), pending: HashSet::new(), current: None }).collect();
        Player { slots, fps, total, stride: 1, playing: false, shown: None, target: 0, skipped: 0, moved: false, stalled: false, clock: 0., moved_shown: true, queue, done }
    }

    fn sample(&self, s: &Slot, n: usize) -> (usize, Option<u32>) {
        let f = (n as f64 / self.fps * s.clip.fps + 1e-4) as usize;
        (f, s.clip.hold.get(f).copied())
    }

    fn ready(&self, n: usize) -> bool {
        self.slots.iter().filter(|s| s.visible).all(|s| self.sample(s, n).1.is_none_or(|k| s.ready.contains_key(&k) || s.current == Some(k)))
    }

    pub fn seek(&mut self, n: usize) {
        self.target = n.min(self.total.saturating_sub(1));
        self.clock = self.target as f64;
        self.moved = true;
        self.stalled = false;
        self.moved_shown = true;
    }

    pub fn clock(&self) -> f64 { self.clock / self.fps }

    pub fn play(&mut self, on: bool) {
        if on { self.skipped = 0 }
        self.playing = on;
        let n = if on && self.target + 1 >= self.total { 0 } else { self.target };
        self.seek(n);
    }

    pub fn set_visible(&mut self, i: usize, on: bool) {
        self.slots[i].visible = on;
        self.slots[i].current = None;
        self.shown = None;
    }

    /// 推進時間；換格時回傳需要上傳到顯示卡的影像。
    /// `music` 是聲音目前播到的秒數；有聲音時影像跟著聲音走。
    pub fn tick(&mut self, dt: f64, music: Option<f64>) -> Vec<(usize, Arc<Picture>)> {
        while let Ok((i, k, r)) = self.done.try_recv() {
            self.slots[i].pending.remove(&k);
            self.slots[i].ready.insert(k, r);
        }
        if self.playing && !(self.stalled && !self.ready(self.target)) {
            if self.stalled {
                self.stalled = false; // 等到了，先顯示這一格再往前
            } else {
                self.clock = music.map_or(self.clock + dt * self.fps, |t| t * self.fps);
                if self.clock >= self.total as f64 { self.clock = 0. }
                self.target = self.clock as usize / self.stride * self.stride;
                if self.shown != Some(self.target) && !self.ready(self.target) {
                    // 來不及就放慢，依序播下一格；固定等同一格，不讓目標繼續往前跑
                    if let Some(n) = self.shown.map(|s| s + self.stride).filter(|&n| n < self.target) { self.target = n }
                    self.stalled = !self.ready(self.target);
                    self.clock = self.target as f64;
                }
            }
        }
        self.schedule();
        let mut up = vec![];
        if self.shown != Some(self.target) && self.ready(self.target) {
            for i in 0..self.slots.len() {
                let (f, k) = self.sample(&self.slots[i], self.target);
                let s = &mut self.slots[i];
                let Some(k) = k else { s.state = "已結束"; s.current = None; continue };
                s.state = if s.clip.frames[f] == crate::hap::MISSING { "缺格" } else { "" };
                if s.visible {
                    match s.ready.get(&k) {
                        Some(Ok(p)) if s.current != Some(k) => { up.push((i, p.clone())); s.current = Some(k) }
                        Some(Err(_)) => s.state = "影格損壞",
                        _ => {}
                    }
                }
            }
            if let (true, false, Some(a)) = (self.playing, self.moved_shown, self.shown) {
                if self.target > a { self.skipped += (self.target - a) / self.stride - 1 }
            }
            self.shown = Some(self.target);
            self.moved_shown = false;
        }
        up
    }

    fn schedule(&mut self) {
        let mut jobs = vec![];
        let lead = if self.playing { LEAD } else { 2 };
        for k in 0..lead {
            let mut n = self.target + k * self.stride;
            if n >= self.total {
                if !self.playing { break }
                n -= self.total; // 循環播放先備妥開頭
                if n >= self.total { break }
            }
            for i in 0..self.slots.len() {
                let s = &self.slots[i];
                if !s.visible { continue }
                if let Some(q) = self.sample(s, n).1 {
                    if !s.ready.contains_key(&q) && !s.pending.contains(&q) { jobs.push((i, q)) }
                }
            }
        }
        let keep: Vec<HashSet<u32>> = self.slots.iter().map(|s| (0..lead).filter_map(|k| {
            let n = self.target + k * self.stride;
            self.sample(s, if n >= self.total { n - self.total } else { n }).1
        }).collect()).collect();
        for (s, k) in self.slots.iter_mut().zip(&keep) { s.ready.retain(|q, _| s.visible && k.contains(q)) }
        let mut g = self.queue.jobs.lock().unwrap();
        let q = g.as_mut().unwrap();
        // 拖時間軸後，還沒開始的舊工作直接取消
        q.retain(|j| {
            let ok = self.slots[j.slot].visible && keep[j.slot].contains(&j.sample);
            if !ok { self.slots[j.slot].pending.remove(&j.sample); }
            ok
        });
        for (slot, sample) in jobs {
            if self.slots[slot].pending.insert(sample) {
                q.push_back(Job { slot, sample, clip: self.slots[slot].clip.clone() });
            }
        }
        drop(g);
        self.queue.bell.notify_all();
    }
}
