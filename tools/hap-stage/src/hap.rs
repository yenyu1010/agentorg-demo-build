//! MOV／MP4 容器與 HAP 影格解析。只讀索引，影像資料由播放時按格讀取。
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub type Res<T> = Result<T, String>;
pub const MISSING: u32 = u32::MAX;

pub fn read_at(f: &File, buf: &mut [u8], off: u64) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_exact_at(f, buf, off);
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            match f.seek_read(&mut buf[done..], off + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

fn be(b: &[u8], p: usize, n: usize) -> Res<u64> {
    let s = p.checked_add(n).and_then(|e| b.get(p..e)).ok_or("檔案結構損壞")?;
    Ok(s.iter().fold(0, |a, &x| a << 8 | x as u64))
}

/// 子 box：回傳 (類型, 內容)
fn boxes(b: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let (mut p, mut out) = (0, vec![]);
    while p + 8 <= b.len() {
        let mut n = be(b, p, 4).unwrap() as usize;
        let kind = b[p + 4..p + 8].try_into().unwrap();
        let mut head = 8;
        if n == 1 {
            n = be(b, p + 8, 8).unwrap_or(0) as usize;
            head = 16;
        } else if n == 0 {
            n = b.len() - p;
        }
        if n < head || n > b.len() - p {
            break;
        }
        out.push((kind, &b[p + head..p + n]));
        p += n;
    }
    out
}

fn find<'a>(b: &'a [u8], path: &[&[u8; 4]]) -> Res<&'a [u8]> {
    path.iter().try_fold(b, |b, k| {
        boxes(b).into_iter().find(|x| &x.0 == *k).map(|x| x.1).ok_or_else(|| "檔案結構損壞".to_string())
    })
}

/// chunk 的 (位移, sample 數)
fn chunks(stbl: &[u8]) -> Res<Vec<(u64, u64)>> {
    let (co, wide) = match find(stbl, &[b"stco"]) {
        Ok(b) => (b, 4),
        Err(_) => (find(stbl, &[b"co64"])?, 8),
    };
    let stsc = find(stbl, &[b"stsc"])?;
    let (runs, mut run) = (be(stsc, 4, 4)? as usize, 0);
    let mut out = vec![];
    for c in 0..be(co, 4, 4)? as usize {
        while run + 1 < runs && be(stsc, 8 + (run + 1) * 12, 4)? as usize <= c + 1 {
            run += 1;
        }
        out.push((be(co, 8 + c * wide, wide)?, be(stsc, 12 + run * 12, 4)?));
    }
    Ok(out)
}

/// 每個 sample 的 (位移, 大小)
fn samples(stbl: &[u8]) -> Res<Vec<(u64, u32)>> {
    let stsz = find(stbl, &[b"stsz"])?;
    let (fixed, count) = (be(stsz, 4, 4)?, be(stsz, 8, 4)? as usize);
    let mut out = vec![];
    for (mut off, n) in chunks(stbl)? {
        for _ in 0..n {
            if out.len() == count {
                return Ok(out);
            }
            let n = if fixed > 0 { fixed } else { be(stsz, 12 + out.len() * 4, 4)? };
            out.push((off, n as u32));
            off += n;
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pcm { I16Le, I16Be, I24Le, I24Be, I32Le, I32Be, F32Le, F32Be }
impl Pcm {
    pub fn bytes(self) -> usize {
        match self { Pcm::I16Le | Pcm::I16Be => 2, Pcm::I24Le | Pcm::I24Be => 3, _ => 4 }
    }
}
pub enum Sound { Pcm(Pcm), Aac(Vec<u8>), Other(String) }

/// 音軌索引
pub struct Audio {
    pub sound: Sound,
    pub channels: usize,
    pub rate: u32,
    pub seconds: f64,
    pub skip: usize, // 編碼器前置取樣（edit list）
    pub parts: Vec<(u64, u32)>,
}

fn open_audio(trak: &[u8]) -> Res<Audio> {
    let stbl = find(trak, &[b"mdia", b"minf", b"stbl"])?;
    let d = find(stbl, &[b"stsd"])?;
    let code = String::from_utf8_lossy(d.get(12..16).ok_or("檔案結構損壞")?).into_owned();
    let ver = be(d, 24, 2)?;
    let (mut channels, mut bits, mut rate) = (be(d, 32, 2)? as usize, be(d, 34, 2)?, (be(d, 40, 4)? >> 16) as u32);
    let mut flags = 0;
    if ver == 2 {
        rate = f64::from_bits(be(d, 48, 8)?) as u32;
        channels = be(d, 56, 4)? as usize;
        bits = be(d, 64, 4)?;
        flags = be(d, 68, 4)?;
    }
    // 小端標記 enda 與 AAC 設定 esds 可能包在 wave 裡，直接搜尋
    let tag = |t: &[u8]| d.windows(4).position(|w| w == t).map(|p| &d[p + 4..]);
    let little = tag(b"enda").is_some_and(|x| x.get(1) == Some(&1));
    let pick = |a, b| Sound::Pcm(if little { a } else { b });
    let sound = match code.as_str() {
        "sowt" => Sound::Pcm(Pcm::I16Le),
        "twos" if bits == 16 => Sound::Pcm(Pcm::I16Be),
        "in24" => pick(Pcm::I24Le, Pcm::I24Be),
        "in32" => pick(Pcm::I32Le, Pcm::I32Be),
        "fl32" => pick(Pcm::F32Le, Pcm::F32Be),
        "lpcm" => match (bits, flags & 1 != 0, flags & 2 != 0) {
            (16, false, false) => Sound::Pcm(Pcm::I16Le),
            (16, false, true) => Sound::Pcm(Pcm::I16Be),
            (24, false, false) => Sound::Pcm(Pcm::I24Le),
            (24, false, true) => Sound::Pcm(Pcm::I24Be),
            (32, false, false) => Sound::Pcm(Pcm::I32Le),
            (32, false, true) => Sound::Pcm(Pcm::I32Be),
            (32, true, false) => Sound::Pcm(Pcm::F32Le),
            (32, true, true) => Sound::Pcm(Pcm::F32Be),
            _ => Sound::Other(code),
        },
        "mp4a" => match tag(b"esds").and_then(asc) { Some(a) => Sound::Aac(a), None => Sound::Other(code) },
        _ => Sound::Other(code),
    };
    if channels == 0 || channels > 32 || rate == 0 {
        return Err("聲音格式損壞".into());
    }
    let mdhd = find(trak, &[b"mdia", b"mdhd"])?;
    let v1 = mdhd.first() == Some(&1);
    let scale = be(mdhd, if v1 { 20 } else { 12 }, 4)?.max(1) as f64;
    let seconds = be(mdhd, if v1 { 24 } else { 16 }, if v1 { 8 } else { 4 })? as f64 / scale;
    let skip = find(trak, &[b"edts", b"elst"]).ok()
        .filter(|e| e.first() == Some(&0) && be(e, 4, 4) == Ok(1))
        .and_then(|e| be(e, 12, 4).ok()).filter(|&t| t < 1 << 31).unwrap_or(0) as f64 / scale * rate as f64;
    let parts = match &sound {
        // PCM 的 stsz 各家寫法不同，改由 chunk 的取樣數推算
        Sound::Pcm(p) => chunks(stbl)?.into_iter().map(|(o, n)| (o, (n as usize * p.bytes() * channels) as u32)).collect(),
        _ => samples(stbl)?,
    };
    Ok(Audio { sound, channels, rate, seconds, skip: skip as usize, parts })
}

/// 從 esds 取出 AudioSpecificConfig（descriptor 5）
fn asc(b: &[u8]) -> Option<Vec<u8>> {
    let mut p = 4;
    loop {
        let (t, mut n) = (*b.get(p)?, 0usize);
        p += 1;
        loop {
            let x = *b.get(p)?;
            p += 1;
            n = n << 7 | (x & 127) as usize;
            if x & 128 == 0 { break }
        }
        match t { 3 => p += 3, 4 => p += 13, 5 => return b.get(p..p + n).map(|x| x.to_vec()), _ => return None }
    }
}

/// 解碼方式。Hap、Dxv 直接交給顯示卡；其餘由 ffmpeg 解成像素
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind { Hap, Dxv, DxvHq, Mp4 }

pub struct Clip {
    pub kind: Kind,
    pub alpha: bool, // 格式本身帶不帶 Alpha 通道
    pub path: PathBuf,
    pub file: File,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub audio: Option<Audio>,
    pub samples: Vec<(u64, u32)>, // 位移、大小
    pub frames: Vec<u32>,         // 時間軸影格 -> sample，MISSING 為缺格
    pub hold: Vec<u32>,           // 缺格時沿用的 sample
}

impl Clip {
    /// 給人看的格式名稱
    pub fn format(&self) -> &str {
        match (self.codec.as_str(), self.kind, self.alpha) {
            ("Hap1", ..) => "HAP",
            ("Hap5", ..) => "HAP Alpha",
            ("HapY", ..) => "HAP Q",
            ("HapM", ..) => "HAP Q Alpha",
            ("Hap7", ..) => "HAP R",
            (_, Kind::DxvHq, _) => "DXV3 高畫質",
            (_, Kind::Dxv, _) => "DXV3 一般畫質",
            ("avc1" | "avc3", ..) => "H.264",
            ("hvc1" | "hev1", ..) => "H.265",
            (x, ..) => x,
        }
    }

    /// 需要 ffmpeg 才能解碼，沒有順播檔時無法即時播放
    pub fn external(&self) -> bool { matches!(self.kind, Kind::DxvHq | Kind::Mp4) }

    pub fn decode(&self, packet: &[u8], take: impl FnMut(usize) -> Vec<u8>) -> Res<Vec<(Tex, Vec<u8>)>> {
        if self.kind == Kind::Dxv { crate::dxv::decode(packet, self.width, self.height, take) } else { decode(packet, self.width, self.height, take) }
    }

    pub fn total(&self) -> usize {
        self.frames.len()
    }

    /// 影像資料總量
    pub fn bytes(&self) -> u64 {
        self.samples.iter().map(|s| s.1 as u64).sum()
    }

    /// 時間軸上沒有影像的格數
    pub fn missing(&self) -> usize {
        self.frames.iter().filter(|&&s| s == MISSING).count()
    }

    pub fn open(path: &Path) -> Res<Clip> {
        let file = File::open(path).map_err(|e| format!("無法開啟：{e}"))?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        let (mut p, mut moov) = (0u64, None);
        while p + 8 <= len {
            let mut h = [0u8; 16];
            let take = (len - p).min(16) as usize;
            read_at(&file, &mut h[..take], p).map_err(|e| format!("讀取失敗：{e}"))?;
            let (mut n, mut head) = (be(&h, 0, 4)?, 8);
            if n == 1 {
                n = be(&h, 8, 8)?;
                head = 16;
            } else if n == 0 {
                n = len - p;
            }
            if n < head || n > len - p {
                break;
            }
            if &h[4..8] == b"moov" {
                if n > 1 << 30 {
                    return Err("檔案結構損壞".into());
                }
                let mut b = vec![0; (n - head) as usize];
                read_at(&file, &mut b, p + head).map_err(|e| format!("讀取失敗：{e}"))?;
                moov = Some(b);
                break;
            }
            p += n;
        }
        let moov = moov.ok_or("檔案不完整（輸出未完成？）或不是 MOV／MP4")?;
        let kind = |t: &[u8]| find(t, &[b"mdia", b"hdlr"]).ok().and_then(|h| h.get(8..12).map(|x| x.to_vec()));
        let traks: Vec<_> = boxes(&moov).into_iter().filter(|b| &b.0 == b"trak").map(|b| b.1).collect();
        let audio = traks.iter().find(|t| kind(t).as_deref() == Some(b"soun")).and_then(|t| open_audio(t).ok());
        let trak = traks.iter().find(|t| kind(t).as_deref() == Some(b"vide")).ok_or("找不到視訊軌")?;
        let mdhd = find(trak, &[b"mdia", b"mdhd"])?;
        let scale = be(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 }, 4)?.max(1) as f64;
        let stbl = find(trak, &[b"mdia", b"minf", b"stbl"])?;
        let stsd = find(stbl, &[b"stsd"])?;
        let codec = String::from_utf8_lossy(stsd.get(12..16).ok_or("檔案結構損壞")?).into_owned();
        let (width, height) = (be(stsd, 40, 2)? as u32, be(stsd, 42, 2)? as u32);
        if width == 0 || height == 0 {
            return Err("檔案結構損壞".into());
        }

        let samples = samples(stbl)?;
        let (kind, alpha) = match codec.as_str() {
            "avc1" | "avc3" | "hvc1" | "hev1" => (Kind::Mp4, false),
            "DXD3" | "DXDI" => {
                let mut h = [0u8; 4];
                let first = samples.iter().find(|s| s.1 >= 12).ok_or("沒有任何影格")?;
                read_at(&file, &mut h, first.0).map_err(|e| format!("讀取失敗：{e}"))?;
                match crate::dxv::kind(&h) {
                    Some((Some(_), a)) => (Kind::Dxv, a),
                    Some((None, a)) => (Kind::DxvHq, a),
                    None => return Err("舊版 DXV，請改用 DXV3 輸出".into()),
                }
            }
            x if x.starts_with("Hap") => (Kind::Hap, matches!(x, "Hap5" | "HapM" | "Hap7")),
            x => return Err(format!("編碼是 {x}，只支援 HAP、DXV3、H.264、H.265")),
        };
        let stts = find(stbl, &[b"stts"])?;
        let mut entries = vec![];
        for i in 0..be(stts, 4, 4)? as usize {
            entries.push((be(stts, 8 + i * 8, 4)?, be(stts, 12 + i * 8, 4)?));
        }
        // 影格率取最常見的間隔（容許 ±1 的捨入），缺格造成的長間隔不列入
        let mut hist = std::collections::HashMap::new();
        for &(n, d) in &entries {
            *hist.entry(d).or_insert(0u64) += n;
        }
        let mode = hist.iter().filter(|x| *x.0 > 0).max_by_key(|x| *x.1).map(|x| *x.0).ok_or("沒有任何影格")?;
        let (sn, st) = entries.iter().filter(|e| e.1.abs_diff(mode) <= 1).fold((0, 0), |a, e| (a.0 + e.0, a.1 + e.0 * e.1));
        let fps = scale * sn as f64 / st as f64;
        let mut times: Vec<i64> = vec![];
        let mut t = 0i64;
        for (n, d) in entries {
            for _ in 0..n {
                if times.len() >= samples.len() { break }
                times.push(t);
                t += d as i64;
            }
        }
        // MP4 的 B 影格解碼順序和顯示順序不同，要換算成顯示時間再排序；編號就是 ffmpeg 輸出的順序
        if let Ok(c) = find(stbl, &[b"ctts"]) {
            let mut k = 0;
            for i in 0..be(c, 4, 4)? as usize {
                let (n, d) = (be(c, 8 + i * 8, 4)? as usize, be(c, 12 + i * 8, 4)? as u32 as i32 as i64);
                for x in times.iter_mut().skip(k).take(n) { *x += d }
                k += n;
            }
            times.sort();
            let first = times.first().copied().unwrap_or(0);
            for x in &mut times { *x -= first }
        }
        let mut frames = vec![];
        for (i, t) in times.into_iter().enumerate() {
            let f = (t as f64 / scale * fps).round() as usize;
            if f > 10_000_000 {
                return Err("時間碼損壞".into());
            }
            if frames.len() <= f {
                frames.resize(f + 1, MISSING);
            }
            frames[f] = i as u32;
        }
        if frames.is_empty() {
            return Err("沒有任何影格".into());
        }
        let mut last = 0;
        let hold = frames.iter().map(|&s| { if s != MISSING { last = s } last }).collect();
        Ok(Clip { kind, alpha, path: path.into(), file, codec, width, height, fps, audio, samples, frames, hold })
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
/// Dxt4：與 Dxt5 相同，但顏色已乘過 Alpha（DXV）。Rgba：ffmpeg 解出的像素
pub enum Tex { Dxt1, Dxt5, Dxt4, YCoCg, Alpha, Bc7, Rgba }

impl Tex {
    pub fn size(self, w: u32, h: u32) -> usize {
        if self == Tex::Rgba { return (w * h * 4) as usize }
        let n = (w.div_ceil(4) * h.div_ceil(4)) as usize;
        n * if matches!(self, Tex::Dxt1 | Tex::Alpha) { 8 } else { 16 }
    }
}

fn section(b: &[u8]) -> Res<(u8, &[u8], &[u8])> {
    let bad = "影格資料損壞";
    let h = b.get(..4).ok_or(bad)?;
    let (mut n, mut at) = (h[0] as usize | (h[1] as usize) << 8 | (h[2] as usize) << 16, 4);
    if n == 0 {
        n = u32::from_le_bytes(b.get(4..8).ok_or(bad)?.try_into().unwrap()) as usize;
        at = 8;
    }
    if n > b.len() - at {
        return Err(bad.into());
    }
    Ok((h[3], &b[at..at + n], &b[at + n..]))
}

/// Alpha 通道裡有沒有任何不是全不透明的地方
pub fn translucent(planes: &[(Tex, Vec<u8>)]) -> bool {
    let solid = |b: &[u8]| {
        let x = u64::from_le_bytes(b[..8].try_into().unwrap()) >> 16;
        b[0] == 255 && (x == 0 || b[1] == 255 && x >> 1 & x >> 2 & !x & 0x2492_4924_9249 == 0)
    };
    match planes {
        [(Tex::Dxt5 | Tex::Dxt4, d)] => d.chunks_exact(16).any(|b| !solid(b)),
        [_, (Tex::Alpha, d)] => d.chunks_exact(8).any(|b| !solid(b)),
        [(Tex::Rgba, d)] => d.chunks_exact(4).any(|p| p[3] != 255),
        _ => false,
    }
}

/// 解壓一格。`take` 提供可重複使用的緩衝區。
pub fn decode(packet: &[u8], w: u32, h: u32, mut take: impl FnMut(usize) -> Vec<u8>) -> Res<Vec<(Tex, Vec<u8>)>> {
    let (kind, body, _) = section(packet)?;
    let mut planes = vec![];
    if kind == 0x0d {
        let mut rest = body;
        while !rest.is_empty() {
            let (k, b, r) = section(rest)?;
            planes.push((k, b));
            rest = r;
        }
    } else {
        planes.push((kind, body));
    }
    planes.into_iter().map(|(kind, body)| {
        let tex = match kind & 15 {
            11 => Tex::Dxt1,
            14 => Tex::Dxt5,
            15 => Tex::YCoCg,
            1 => Tex::Alpha,
            12 => Tex::Bc7,
            _ => return Err("不支援的 HAP 格式".to_string()),
        };
        let size = tex.size(w, h);
        let mut out = take(size);
        let bad = |_| "影格資料損壞".to_string();
        let mut put = |compressed: bool, src: &[u8], at: usize| -> Res<usize> {
            let dst = out.get_mut(at..).ok_or("影格資料損壞")?;
            if compressed {
                snap::raw::Decoder::new().decompress(src, dst).map_err(bad)
            } else {
                dst.get_mut(..src.len()).ok_or("影格資料損壞")?.copy_from_slice(src);
                Ok(src.len())
            }
        };
        let got = match kind >> 4 {
            10 => put(false, body, 0)?,
            11 => put(true, body, 0)?,
            12 => {
                let (_, mut info, data) = section(body)?;
                let (mut kinds, mut sizes, mut offs) = (&[][..], vec![], None);
                let u32s = |b: &[u8]| b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap()) as usize).collect::<Vec<_>>();
                while !info.is_empty() {
                    let (k, b, r) = section(info)?;
                    match k { 2 => kinds = b, 3 => sizes = u32s(b), 4 => offs = Some(u32s(b)), _ => {} }
                    info = r;
                }
                let (mut src, mut dst) = (0, 0);
                for (i, &k) in kinds.iter().enumerate() {
                    let n = *sizes.get(i).ok_or("影格資料損壞")?;
                    let o = offs.as_ref().and_then(|o| o.get(i).copied()).unwrap_or(src);
                    src = o + n;
                    dst += put(k == 11, data.get(o..src).ok_or("影格資料損壞")?, dst)?;
                }
                dst
            }
            _ => return Err("不支援的 HAP 格式".into()),
        };
        if got != size { Err("影格資料損壞".into()) } else { Ok((tex, out)) }
    }).collect()
}

/// 直接由壓縮區塊的端點顏色判斷亮度，不必還原像素。回傳 (黑色區塊比例, 平均亮度)；BC7 不支援。
pub fn darkness(planes: &[(Tex, Vec<u8>)], level: u8) -> Option<(f32, f32)> {
    let (tex, data) = planes.first()?;
    let alpha = planes.get(1).map(|p| &p.1);
    let peak565 = |b: &[u8]| {
        let one = |c: u16| ((c >> 11) * 255 / 31).max((c >> 5 & 63) * 255 / 63).max((c & 31) * 255 / 31) as u32;
        one(u16::from_le_bytes([b[0], b[1]])).max(one(u16::from_le_bytes([b[2], b[3]])))
    };
    // BC4 區塊：a0<=a1 時調色盤另含固定的 0 與 255
    let peak_bc4 = |b: &[u8]| {
        if b[0] > b[1] { return b[0] as u32 }
        let bits = u64::from_le_bytes(b[..8].try_into().unwrap()) >> 16;
        if bits & bits >> 1 & bits >> 2 & 0x2492_4924_9249 != 0 { 255 } else { b[1] as u32 }
    };
    let step = if *tex == Tex::Dxt1 || *tex == Tex::Alpha { 8 } else { 16 };
    let (mut black, mut sum, n) = (0u32, 0u64, data.len() / step);
    for (i, b) in data.chunks_exact(step).enumerate() {
        let mut v = match tex {
            Tex::Dxt1 => peak565(b),
            Tex::Dxt5 => peak565(&b[8..]) * peak_bc4(b) / 255,
            Tex::Dxt4 => peak565(&b[8..]),
            Tex::YCoCg | Tex::Alpha => peak_bc4(b),
            Tex::Bc7 | Tex::Rgba => return None,
        };
        if let Some(a) = alpha {
            v = v * peak_bc4(a.get(i * 8..i * 8 + 8)?) / 255;
        }
        black += (v <= level as u32) as u32;
        sum += v as u64;
    }
    Some((black as f32 / n as f32, sum as f32 / n as f32))
}
