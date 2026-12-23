//! 多支同步播放：所有螢幕都備妥同一格才一起換畫面。播放時優先用順播檔，停下來換回原始畫質。
use crate::hap::{read_at, Clip, Kind, Tex, MISSING};
use crate::proxy::{self, Proxy};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

const POOL_BYTES: usize = 800 << 20;
type Pool = Arc<Mutex<(usize, Vec<Vec<u8>>)>>;

pub struct Picture { pub planes: Vec<(Tex, Vec<u8>)>, pub size: (u32, u32), pub crop: (f32, f32), pool: Pool }
impl Drop for Picture {
    fn drop(&mut self) {
        let mut p = self.pool.lock().unwrap();
        for (_, b) in self.planes.drain(..) {
            if p.0 + b.len() <= POOL_BYTES { p.0 += b.len(); p.1.push(b) }
        }
    }
}

/// 影像的來源：第幾個 sample、是否為順播檔
type Key = (u32, bool);
struct Job { slot: usize, key: Key, clip: Arc<Clip>, proxy: Option<Arc<Proxy>> }
struct Queue { jobs: Mutex<Option<VecDeque<Job>>>, bell: Condvar }
type Done = (usize, Key, Result<Arc<Picture>, String>);

/// 累計值，用來找瓶頸
#[derive(Default)]
pub struct Load { pub bytes: AtomicU64, pub read_us: AtomicU64, pub decode_us: AtomicU64, pub jobs: AtomicU64 }

pub struct Slot {
    pub clip: Arc<Clip>,
    pub proxy: Option<Arc<Proxy>>,
    pub visible: bool,
    pub state: &'static str,
    ready: HashMap<Key, Result<Arc<Picture>, String>>,
    pending: HashSet<Key>,
    current: Option<Key>,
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
    pub preroll: bool,   // 剛按播放，先備妥幾格再開始
    pub exporting: bool, // 輸出影片中：依序一格一格準備
    pub load: Arc<Load>,
    clock: f64,
    moved_shown: bool,   // 跳轉後的第一格不算掉格
    sharp: bool,         // 目前要顯示原始畫質
    sharp_shown: bool,
    touched: Instant,
    queue: Arc<Queue>,
    done: Receiver<Done>,
}

impl Drop for Player {
    fn drop(&mut self) {
        *self.queue.jobs.lock().unwrap() = None;
        self.queue.bell.notify_all();
    }
}

fn worker(q: Arc<Queue>, tx: Sender<Done>, pool: Pool, load: Arc<Load>, wake: Arc<dyn Fn() + Send + Sync>) {
    let mut buf = vec![];
    // 每個執行緒自己開檔：Windows 上共用同一個檔案代號時，讀取會排隊
    let mut files: HashMap<(usize, bool), File> = HashMap::new();
    let take = |n: usize| {
        let mut p = pool.lock().unwrap();
        if let Some(i) = p.1.iter().rposition(|b| b.len() == n) { p.0 -= n; return p.1.swap_remove(i) }
        // 沒有合用的就丟掉舊的，避免切換畫質後佔住記憶體
        if p.0 > POOL_BYTES / 2 { if let Some(b) = p.1.pop() { p.0 -= b.len() } }
        drop(p);
        vec![0; n]
    };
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
        let c = &job.clip;
        let i = job.key.0 as usize;
        let (path, (off, n)) = match &job.proxy { Some(p) => (&p.path, p.index[i]), None => (&c.path, c.samples[i]) };
        let r = (|| {
            if n == 0 { return Err("影格損壞".to_string()) }
            if job.proxy.is_none() && c.external() {
                let (t, mut px) = (Instant::now(), vec![]);
                crate::ffmpeg::Reader::new(c, Some(i), c.width, c.height)?.next(&mut px).ok_or("影格損壞")?;
                if c.kind == Kind::DxvHq { px.chunks_exact_mut(4).for_each(|p| p[3] = 255) }
                load.decode_us.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
                return Ok(Arc::new(Picture { planes: vec![(Tex::Rgba, px)], size: (c.width, c.height), crop: (1., 1.), pool: pool.clone() }));
            }
            let id = (job.slot, job.key.1);
            if !files.contains_key(&id) { files.insert(id, File::open(path).map_err(|e| e.to_string())?); }
            buf.resize(n as usize, 0);
            let t = Instant::now();
            read_at(&files[&id], &mut buf, off).map_err(|e| e.to_string())?;
            let u = Instant::now();
            let (planes, size, crop) = match &job.proxy {
                Some(p) => (vec![(Tex::Dxt1, proxy::unpack(&buf, p.size, take)?)], p.size, p.crop),
                None => {
                    let size = (c.width.next_multiple_of(4), c.height.next_multiple_of(4));
                    (c.decode(&buf, take)?, size, (c.width as f32 / size.0 as f32, c.height as f32 / size.1 as f32))
                }
            };
            load.jobs.fetch_add(1, Relaxed);
            load.bytes.fetch_add(n as u64, Relaxed);
            load.read_us.fetch_add((u - t).as_micros() as u64, Relaxed);
            load.decode_us.fetch_add(u.elapsed().as_micros() as u64, Relaxed);
            Ok(Arc::new(Picture { planes, size, crop, pool: pool.clone() }))
        })();
        if tx.send((job.slot, job.key, r)).is_err() { return }
        wake();
    }
}

impl Player {
    pub fn new(clips: Vec<Arc<Clip>>, fps: f64, threads: usize, wake: Arc<dyn Fn() + Send + Sync>) -> Player {
        let queue = Arc::new(Queue { jobs: Mutex::new(Some(VecDeque::new())), bell: Condvar::new() });
        let (tx, done) = channel();
        let (pool, load) = (Pool::default(), Arc::<Load>::default());
        for _ in 0..threads {
            let (q, t, p, l, w) = (queue.clone(), tx.clone(), pool.clone(), load.clone(), wake.clone());
            std::thread::spawn(move || worker(q, t, p, l, w));
        }
        let total = clips.iter().map(|c| (c.total() as f64 / c.fps * fps - 1e-4).ceil() as usize).max().unwrap_or(0);
        let slots = clips.into_iter().map(|clip| Slot { clip, proxy: None, visible: true, state: "", ready: HashMap::new(), pending: HashSet::new(), current: None }).collect();
        Player { slots, fps, total, stride: 1, playing: false, shown: None, target: 0, skipped: 0, moved: false, stalled: false, exporting: false, preroll: false, load, clock: 0., moved_shown: true, sharp: true, sharp_shown: true, touched: Instant::now(), queue, done }
    }

    /// 目前播放每秒需要從硬碟讀多少
    pub fn need(&self) -> f64 {
        self.slots.iter().filter(|s| s.visible).map(|s| {
            let n = s.proxy.as_ref().map_or_else(|| s.clip.bytes(), |p| p.index.iter().map(|x| x.1 as u64).sum());
            n as f64 / (s.clip.total() as f64 / s.clip.fps) / self.stride as f64
        }).sum()
    }

    fn key(&self, s: &Slot, n: usize) -> (usize, Option<Key>) {
        let f = (n as f64 / self.fps * s.clip.fps + 1e-4) as usize;
        if s.clip.external() && s.proxy.is_none() && !self.sharp && f < s.clip.total() { return (f, None) } // 播放中解不出來，維持原畫面
        (f, s.clip.hold.get(f).map(|&k| (k, s.proxy.is_some() && !self.sharp)))
    }

    fn ready(&self, n: usize) -> bool {
        self.slots.iter().filter(|s| s.visible).all(|s| self.key(s, n).1.is_none_or(|k| s.ready.contains_key(&k) || s.current == Some(k)))
    }

    pub fn seek(&mut self, n: usize) {
        self.target = n.min(self.total.saturating_sub(1));
        self.clock = self.target as f64;
        self.moved = true;
        self.stalled = false;
        self.preroll = self.playing;
        self.moved_shown = true;
        self.touched = Instant::now();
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

    /// 全部重新上傳一次
    pub fn refresh(&mut self) { self.shown = None; for s in &mut self.slots { s.current = None } }

    pub fn set_proxy(&mut self, i: usize, p: Option<Arc<Proxy>>) { self.slots[i].proxy = p }

    /// 停下來後還要再畫，直到換成原始畫質
    pub fn settling(&self) -> bool { !self.playing && !self.sharp_shown }

    /// 推進時間；換格時回傳需要上傳到顯示卡的影像。
    /// `music` 是聲音目前播到的秒數；有聲音時聲音不停，影像來不及就略過幾格追上。
    /// 沒有聲音時影像放慢，不略過。
    pub fn tick(&mut self, dt: f64, music: Option<f64>) -> Vec<(usize, Arc<Picture>)> {
        while let Ok((i, k, r)) = self.done.try_recv() {
            self.slots[i].pending.remove(&k);
            self.slots[i].ready.insert(k, r);
        }
        // 拖時間軸時先用順播檔，停住 0.25 秒才讀原始檔
        self.sharp = !self.playing && !self.exporting && self.touched.elapsed().as_secs_f32() > 0.25;
        if self.preroll {
            let n = 6.min((self.total - self.target).div_ceil(self.stride));
            self.preroll = self.touched.elapsed().as_secs_f32() < 1.5 && !(0..n).all(|k| self.ready(self.target + k * self.stride));
        } else if self.playing && !(self.stalled && !self.ready(self.target)) {
            if self.stalled {
                self.stalled = false; // 等到了，先顯示這一格再往前
            } else {
                self.clock = music.map_or(self.clock + dt * self.fps, |t| t * self.fps);
                if self.clock >= self.total as f64 { self.clock = 0. }
                self.target = self.clock as usize / self.stride * self.stride;
                if self.shown != Some(self.target) && !self.ready(self.target) && music.is_some() {
                    self.stalled = true;
                } else if self.shown != Some(self.target) && !self.ready(self.target) {
                    // 來不及就放慢，依序播下一格；固定等同一格，不讓目標繼續往前跑
                    if let Some(n) = self.shown.map(|s| s + self.stride).filter(|&n| n < self.target) { self.target = n }
                    self.stalled = !self.ready(self.target);
                    self.clock = self.target as f64;
                }
            }
        }
        if self.playing && self.stalled {
            // 等待期間聲音仍在走，播到結尾要回頭
            if music.is_some_and(|t| t * self.fps >= self.total as f64) { self.clock = 0.; self.target = 0 }
        }
        self.schedule();
        let mut up = vec![];
        if (self.shown != Some(self.target) || (self.sharp && !self.sharp_shown)) && self.ready(self.target) {
            for i in 0..self.slots.len() {
                let (f, k) = self.key(&self.slots[i], self.target);
                let s = &mut self.slots[i];
                let Some(k) = k else {
                    if f < s.clip.total() { s.state = "要先產生順播檔"; continue }
                    s.state = "已結束";
                    s.current = None;
                    continue
                };
                s.state = if s.clip.frames[f] == MISSING { "缺格" } else { "" };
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
            self.sharp_shown = self.sharp;
            self.moved_shown = false;
        }
        up
    }

    fn schedule(&mut self) {
        // 順播檔很小，可以多備一些；原始檔一格就將近 100 MB
        let light = !self.sharp && self.slots.iter().all(|s| !s.visible || s.proxy.is_some());
        let lead = if !self.playing && !self.exporting { 1 } else if light { 24 } else { 6 };
        let frames: Vec<usize> = (0..lead.min(self.total.div_ceil(self.stride)))
            .map(|k| (self.target + k * self.stride) % self.total.max(1)).collect(); // 超過結尾就備妥開頭（循環）
        let plan: Vec<Vec<(usize, Key)>> = frames.iter().map(|&n| {
            self.slots.iter().enumerate().filter(|x| x.1.visible).filter_map(|(i, s)| self.key(s, n).1.map(|k| (i, k))).collect()
        }).collect();
        let mut keep: Vec<HashSet<Key>> = vec![HashSet::new(); self.slots.len()];
        for &(i, k) in plan.iter().flatten() { keep[i].insert(k); }
        for (s, k) in self.slots.iter_mut().zip(&keep) { s.ready.retain(|q, _| k.contains(q)) }
        let mut g = self.queue.jobs.lock().unwrap();
        let q = g.as_mut().unwrap();
        // 拖時間軸後，還沒開始的舊工作直接取消
        q.retain(|j| {
            let ok = keep[j.slot].contains(&j.key);
            if !ok { self.slots[j.slot].pending.remove(&j.key); }
            ok
        });
        let before = q.len();
        for (slot, key) in plan.into_iter().flatten() {
            let s = &mut self.slots[slot];
            if s.current != Some(key) && !s.ready.contains_key(&key) && s.pending.insert(key) {
                q.push_back(Job { slot, key, clip: s.clip.clone(), proxy: s.proxy.clone().filter(|_| key.1) });
            }
        }
        let wake = q.len() > before;
        drop(g);
        if wake { self.queue.bell.notify_all() }
    }
}
