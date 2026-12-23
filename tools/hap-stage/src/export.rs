//! 輸出 MP4：把目前視角的畫面一格一格畫好、編成 H.264，連同聲音（AAC）寫成檔案。
//! 不是錄螢幕：電腦再慢也不會掉格，只是輸出久一點。
use crate::hap::Res;
use crate::sound::Track;
use crate::view::M4;
use openh264::encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, Profile, QpRange, RateControlMode, UsageType, VuiConfig};
use openh264::formats::YUVSlices;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;

pub const SIZES: [(&str, u32, u32); 3] = [("1080p", 1920, 1080), ("4K", 3840, 2160), ("720p", 1280, 720)];

/// 要顯示卡另外畫的一格
pub struct Shot { pub w: u32, pub h: u32, pub vp: M4, pub taken: Arc<AtomicUsize>, pub waiting: Arc<AtomicUsize>, pub to: SyncSender<Vec<u8>> }

pub struct Export {
    pub path: PathBuf,
    pub size: (u32, u32),
    pub vp: M4,
    pub from: usize,
    pub to: usize, // 不含
    pub next: usize,
    pub asked: bool, // next 這格已經請顯示卡畫了
    pub taken: Arc<AtomicUsize>,
    waiting: Arc<AtomicUsize>,
    send: Option<SyncSender<Vec<u8>>>,
    done: Receiver<Res<()>>,
    stop: Arc<AtomicBool>,
    pub began: std::time::Instant,
}

impl Export {
    pub fn start(path: PathBuf, size: (u32, u32), vp: M4, range: (usize, usize), fps: f64, music: Option<Arc<Track>>) -> Export {
        let (send, frames) = sync_channel::<Vec<u8>>(8);
        let (tx, done) = std::sync::mpsc::channel();
        let (waiting, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (p, w, s, count) = (path.clone(), waiting.clone(), stop.clone(), range.1 - range.0);
        std::thread::spawn(move || {
            let part = p.with_extension("mp4.part");
            let work = || -> Res<()> {
                let mut m = Writer::new(&part, size, fps, music, range.0)?;
                for rgba in frames.iter() { m.frame(&rgba)?; w.fetch_sub(1, Relaxed); if s.load(Relaxed) { return Err("已取消".into()) } }
                if m.video.sizes.len() < count { return Err("已取消".into()) }
                m.finish()?;
                std::fs::rename(&part, &p).map_err(|e| format!("無法存檔：{e}"))
            };
            let r = work();
            if r.is_err() { let _ = std::fs::remove_file(&part); }
            let _ = tx.send(r);
        });
        Export { path, size, vp, from: range.0, to: range.1, next: range.0, asked: false, taken: Default::default(), waiting, send: Some(send), done, stop, began: std::time::Instant::now() }
    }

    /// 編碼來不及時先等一下
    pub fn busy(&self) -> bool { self.waiting.load(Relaxed) >= 4 }
    pub fn shot(&self) -> Option<Shot> { Some(Shot { w: self.size.0, h: self.size.1, vp: self.vp, taken: self.taken.clone(), waiting: self.waiting.clone(), to: self.send.clone()? }) }
    /// 畫面都送出了，等編碼寫完
    pub fn close(&mut self) { self.send = None }
    pub fn cancel(&mut self) { self.stop.store(true, Relaxed); self.send = None }
    pub fn result(&self) -> Option<Res<()>> { self.done.try_recv().ok() }
    pub fn progress(&self) -> f32 { (self.next - self.from) as f32 / (self.to - self.from).max(1) as f32 }
}

// ---------- 編碼與 MP4 檔 ----------

#[derive(Default)]
struct Trail { sizes: Vec<u32>, spots: Vec<u64>, keys: Vec<u32> }

struct Audio { enc: fdk_aac::enc::Encoder, track: Arc<Track>, at: usize, end: usize, total: usize, frame: usize, delay: u32, asc: Vec<u8>, trail: Trail }

pub struct Writer {
    out: BufWriter<File>,
    pos: u64,
    size: (usize, usize),
    scale: u32, // 時間單位：每秒幾格 × step
    step: u32,
    enc: Encoder,
    yuv: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    video: Trail,
    audio: Option<Audio>,
}

const HEAD: u64 = 32 + 16; // ftyp + 64 位元長度的 mdat 開頭

/// 29.97、23.976 這類用 1001 表示，其他照實
fn timing(fps: f64) -> (u32, u32) {
    let n = (fps * 1.001).round();
    if (fps - n / 1.001).abs() < 0.003 && (fps - fps.round()).abs() > 0.01 { (n as u32 * 1000, 1001) } else { ((fps * 1000.).round() as u32, 1000) }
}

impl Writer {
    pub fn new(path: &Path, (w, h): (u32, u32), fps: f64, music: Option<Arc<Track>>, from: usize) -> Res<Writer> {
        let mut out = BufWriter::with_capacity(1 << 20, File::create(path).map_err(|e| format!("無法建立檔案：{e}"))?);
        out.write_all(&[0; HEAD as usize]).map_err(|e| format!("無法寫入：{e}"))?;
        let rate = (w as f64 * h as f64 * fps * 0.26).clamp(4e6, 90e6) as u32;
        let cfg = EncoderConfig::new().bitrate(BitRate::from_bps(rate)).max_frame_rate(FrameRate::from_hz(fps as f32)).skip_frames(false)
            .rate_control_mode(RateControlMode::Quality).usage_type(UsageType::CameraVideoRealTime).profile(Profile::High).complexity(Complexity::Medium)
            .qp(QpRange::new(8, 34)).intra_frame_period(IntraFramePeriod::from_num_frames((fps * 2.).round().max(1.) as u32)).background_detection(false).vui(VuiConfig::bt709());
        let enc = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg).map_err(|e| format!("無法啟動編碼器：{e}"))?;
        let audio = match music.filter(|t| !t.data.is_empty()) {
            None => None,
            Some(track) => {
                use fdk_aac::enc::*;
                let enc = Encoder::new(EncoderParams { bit_rate: BitRate::Cbr(256_000), sample_rate: track.rate, transport: Transport::Raw, channels: ChannelMode::Stereo, audio_object_type: AudioObjectType::Mpeg4LowComplexity }).map_err(|e| format!("聲音無法編碼（{} Hz）：{e}", track.rate))?;
                let i = enc.info().map_err(|e| format!("聲音無法編碼：{e}"))?;
                let start = (from as f64 / fps * track.rate as f64).round() as usize;
                Some(Audio { asc: i.confBuf[..i.confSize as usize].to_vec(), frame: i.frameLength as usize, delay: i.nDelay, enc, at: start, end: start, total: start, track, trail: Trail::default() })
            }
        };
        let (scale, step) = timing(fps);
        Ok(Writer { out, pos: HEAD, size: (w as usize, h as usize), scale, step, enc, yuv: vec![0; (w * h * 3 / 2) as usize], sps: vec![], pps: vec![], video: Trail::default(), audio })
    }

    /// 由下往上排列的 RGBA
    pub fn frame(&mut self, rgba: &[u8]) -> Res<()> {
        let (w, h) = self.size;
        yuv709(rgba, w, h, &mut self.yuv);
        let (y, uv) = self.yuv.split_at(w * h);
        let (u, v) = uv.split_at(w * h / 4);
        let bits = self.enc.encode(&YUVSlices::new((y, u, v), (w, h), (w, w / 2, w / 2))).map_err(|e| format!("影像編碼失敗：{e}"))?.to_vec();
        let (mut data, mut key) = (vec![], false);
        for n in nals(&bits) {
            match n[0] & 31 {
                7 => self.sps = n.to_vec(),
                8 => self.pps = n.to_vec(),
                9 => {}
                t => { key |= t == 5; data.extend((n.len() as u32).to_be_bytes()); data.extend(n) }
            }
        }
        if data.is_empty() { return Err("影像編碼失敗".into()) }
        if key { self.video.keys.push(self.video.sizes.len() as u32 + 1) }
        self.video.spots.push(self.pos);
        self.video.sizes.push(data.len() as u32);
        self.write(&data)?;
        let sec = self.video.sizes.len() as f64 * self.step as f64 / self.scale as f64;
        self.sound(sec, false)
    }

    fn write(&mut self, d: &[u8]) -> Res<()> { self.pos += d.len() as u64; self.out.write_all(d).map_err(|e| format!("無法寫入，硬碟可能滿了：{e}")) }

    /// 把聲音編到第 sec 秒；影片比聲音長的部分補靜音
    fn sound(&mut self, sec: f64, last: bool) -> Res<()> {
        let Some(mut a) = self.audio.take() else { return Ok(()) };
        a.end = a.total + (sec * a.track.rate as f64).round() as usize;
        let stop = a.end + if last { a.delay as usize + a.frame } else { 0 };
        let mut buf = vec![0u8; 8192];
        while a.at + a.frame <= stop {
            let pcm: Vec<i16> = (a.at..a.at + a.frame).flat_map(|i| if i < a.end || !last { a.track.data.get(i).copied().unwrap_or_default() } else { [0; 2] }).collect();
            a.at += a.frame;
            let r = a.enc.encode(&pcm, &mut buf).map_err(|e| format!("聲音編碼失敗：{e}"))?;
            if r.output_size == 0 { continue }
            a.trail.spots.push(self.pos);
            a.trail.sizes.push(r.output_size as u32);
            self.write(&buf[..r.output_size])?;
        }
        self.audio = Some(a);
        Ok(())
    }

    pub fn finish(mut self) -> Res<()> {
        let n = self.video.sizes.len() as u32;
        let sec = n as f64 * self.step as f64 / self.scale as f64;
        self.sound(sec, true)?;
        let moov = self.moov(n);
        let mdat = self.pos - 32;
        let err = |e: std::io::Error| format!("無法寫入，硬碟可能滿了：{e}");
        self.out.write_all(&moov).map_err(err)?;
        self.out.seek(SeekFrom::Start(0)).map_err(err)?;
        let mut head = atom(b"ftyp", &[b"isom\0\0\x02\0isomiso2avc1mp41"]);
        head.extend(1u32.to_be_bytes());
        head.extend(b"mdat");
        head.extend(mdat.to_be_bytes());
        self.out.write_all(&head).map_err(err)?;
        self.out.flush().map_err(err)
    }

    fn moov(&self, n: u32) -> Vec<u8> {
        let ms = (n as u64 * self.step as u64 * 1000 / self.scale as u64) as u32;
        let be = |v: &[u32]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
        const ONE: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
        let (w, h) = (self.size.0 as u32, self.size.1 as u32);
        let head = |id: u32, vol: u32, w: u32, h: u32| atom(b"tkhd", &[&be(&[7, 0, 0, id, 0, ms, 0, 0, 0, vol << 16]), &be(&ONE), &be(&[w << 16, h << 16])]);
        let media = |scale: u32, len: u32, kind: &[u8; 4], name: &[u8], info: Vec<u8>, table: Vec<u8>| {
            let dinf = atom(b"dinf", &[&atom(b"dref", &[&be(&[0, 1]), &atom(b"url ", &[&be(&[1])])])]);
            atom(b"mdia", &[&atom(b"mdhd", &[&be(&[0, 0, 0, scale, len, 0x55c4_0000])]), &atom(b"hdlr", &[&be(&[0, 0]), kind, &be(&[0, 0, 0]), name]), &atom(b"minf", &[&info, &dinf, &table])])
        };
        let tables = |t: &Trail, entry: Vec<u8>, step: u32| {
            let count = t.sizes.len() as u32;
            let spots: Vec<u8> = t.spots.iter().flat_map(|x| x.to_be_bytes()).collect();
            let keys = if t.keys.is_empty() { vec![] } else { atom(b"stss", &[&be(&[0, t.keys.len() as u32]), &be(&t.keys)]) };
            atom(b"stbl", &[&atom(b"stsd", &[&be(&[0, 1]), &entry]), &atom(b"stts", &[&be(&[0, 1, count, step])]), &keys, &atom(b"stsc", &[&be(&[0, 1, 1, 1, 1])]), &atom(b"stsz", &[&be(&[0, 0, count]), &be(&t.sizes)]), &atom(b"co64", &[&be(&[0, count]), &spots])])
        };
        let s = &self.sps;
        let mut avcc = vec![1, s[1], s[2], s[3], 0xff, 0xe1];
        avcc.extend((s.len() as u16).to_be_bytes());
        avcc.extend(s);
        avcc.push(1);
        avcc.extend((self.pps.len() as u16).to_be_bytes());
        avcc.extend(&self.pps);
        if s[1] >= 100 { avcc.extend([0xfd, 0xf8, 0xf8, 0]) } // High：4:2:0、8 位元
        let avc1 = atom(b"avc1", &[&be(&[0, 1, 0, 0, 0, 0, w << 16 | h, 0x48_0000, 0x48_0000, 0]), &[0, 1], &[0; 32], &[0, 24, 0xff, 0xff], &atom(b"avcC", &[&avcc]), &atom(b"colr", &[b"nclx\0\x01\0\x01\0\x01\0"])]);
        let video = atom(b"trak", &[&head(1, 0, w, h), &media(self.scale, n * self.step, b"vide", b"Video\0", atom(b"vmhd", &[&be(&[1, 0, 0])]), tables(&self.video, avc1, self.step))]);
        let audio = self.audio.as_ref().map_or(vec![], |a| {
            let tag = |t: u8, d: &[u8]| { let mut v = vec![t, 0x80, 0x80, 0x80, d.len() as u8]; v.extend(d); v };
            let mut dec = vec![0x40, 0x15, 0, 0x18, 0];
            dec.extend(be(&[256_000, 256_000]));
            dec.extend(tag(5, &a.asc));
            let mut es = vec![0, 2, 0];
            es.extend(tag(4, &dec));
            es.extend(tag(6, &[2]));
            let mp4a = atom(b"mp4a", &[&be(&[0, 1, 0, 0, 2 << 16 | 16, 0, a.track.rate << 16]), &atom(b"esds", &[&be(&[0]), &tag(3, &es)])]);
            let len = a.trail.sizes.len() as u32 * a.frame as u32;
            // 編碼器前面多出的一小段不播
            let skip = atom(b"edts", &[&atom(b"elst", &[&be(&[0, 1, ms, a.delay, 0x10000])])]);
            atom(b"trak", &[&head(2, 0x100, 0, 0), &skip, &media(a.track.rate, len, b"soun", b"Sound\0", atom(b"smhd", &[&be(&[0, 0])]), tables(&a.trail, mp4a, a.frame as u32))])
        });
        let mvhd = atom(b"mvhd", &[&be(&[0, 0, 0, 1000, ms, 0x10000, 0x100_0000, 0, 0]), &be(&ONE), &[0; 24], &be(&[3])]);
        atom(b"moov", &[&mvhd, &video, &audio])
    }
}

fn atom(name: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let n = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut v = Vec::with_capacity(n);
    v.extend((n as u32).to_be_bytes());
    v.extend(name);
    for p in parts { v.extend(*p) }
    v
}

/// 以 00 00 01 分開的區塊
fn nals(b: &[u8]) -> Vec<&[u8]> {
    let mut at = vec![];
    let mut i = 0;
    while i + 3 <= b.len() { if b[i..i + 3] == [0, 0, 1] { at.push(i); i += 3 } else { i += 1 } }
    at.iter().enumerate().map(|(k, &a)| {
        let mut e = at.get(k + 1).copied().unwrap_or(b.len());
        while e > a + 4 && b[e - 1] == 0 { e -= 1 }
        &b[a + 3..e]
    }).filter(|n| !n.is_empty()).collect()
}

/// RGBA（由下往上）轉 BT.709 的 4:2:0
fn yuv709(rgba: &[u8], w: usize, h: usize, out: &mut [u8]) {
    let (y, uv) = out.split_at_mut(w * h);
    let (u, v) = uv.split_at_mut(w * h / 4);
    let n = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let rows = (h / 2).div_ceil(n);
    std::thread::scope(|s| for (k, ((y, u), v)) in y.chunks_mut(rows * 2 * w).zip(u.chunks_mut(rows * w / 2)).zip(v.chunks_mut(rows * w / 2)).enumerate() {
        s.spawn(move || for j in 0..u.len() / (w / 2) {
            let line = |r: usize| { let r = h - 1 - (k * rows * 2 + j * 2 + r); &rgba[r * w * 4..(r + 1) * w * 4] };
            let (a, b) = (line(0), line(1));
            for (r, l) in [a, b].into_iter().enumerate() {
                for (o, p) in y[(j * 2 + r) * w..][..w].iter_mut().zip(l.chunks_exact(4)) { *o = ((11966 * p[0] as i32 + 40254 * p[1] as i32 + 4064 * p[2] as i32 + (16 << 16) + 32768) >> 16) as u8 }
            }
            for i in 0..w / 2 {
                let c = |k: usize| a[i * 8 + k] as i32 + a[i * 8 + 4 + k] as i32 + b[i * 8 + k] as i32 + b[i * 8 + 4 + k] as i32;
                let (r, g, bl) = (c(0), c(1), c(2));
                u[j * w / 2 + i] = ((-6596 * r - 22189 * g + 28785 * bl + (128 << 18) + (1 << 17)) >> 18).clamp(0, 255) as u8;
                v[j * w / 2 + i] = ((28785 * r - 26145 * g - 2640 * bl + (128 << 18) + (1 << 17)) >> 18).clamp(0, 255) as u8;
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_and_timing() {
        assert_eq!((timing(30.), timing(29.97), timing(24000. / 1001.), timing(25.)), ((30000, 1000), (30000, 1001), (24000, 1001), (25000, 1000)));
        for (rgb, want) in [([255u8, 255, 255], [235u8, 128, 128]), ([0; 3], [16, 128, 128]), ([255, 0, 0], [63, 102, 240]), ([0, 0, 255], [32, 240, 118])] {
            let px: Vec<u8> = [rgb[0], rgb[1], rgb[2], 255].repeat(16);
            let mut o = vec![0; 24];
            yuv709(&px, 4, 4, &mut o);
            for (a, b) in [o[0], o[16], o[20]].into_iter().zip(want) { assert!(a.abs_diff(b) <= 1, "{rgb:?} {o:?}") }
        }
        assert_eq!(nals(&[0, 0, 0, 1, 7, 1, 0, 0, 1, 8, 2]), [&[7u8, 1][..], &[8, 2]]);
    }
}
