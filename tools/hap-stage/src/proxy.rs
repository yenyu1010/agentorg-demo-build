//! 順播檔：由原始 HAP 縮小成 DXT1，播放時硬碟與顯示卡負擔大減。同時保存逐格檢查結果。
use crate::hap::{read_at, Clip, Res, Tex};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"HAPSTG02";
const ROW: usize = 26;
const FOOT: usize = 28;

#[derive(Clone, Copy, Default)]
pub struct Stat { pub hash: u64, pub black: bool, pub luma: f32, pub broken: bool, pub clear: Option<bool> } // clear：Alpha 有沒有用到；舊檔不知道

pub struct Proxy {
    pub path: PathBuf,
    pub size: (u32, u32),  // 材質尺寸（4 的倍數）
    pub crop: (f32, f32),  // 有效畫面比例
    pub index: Vec<(u64, u32)>,
    pub stats: Vec<Stat>,
}

pub fn default_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("hap-stage-cache")
}

/// 大畫面縮為 1/4，小畫面縮為 1/2
pub fn scale(w: u32, h: u32) -> u32 { if w as u64 * h as u64 > 3_000_000 { 4 } else { 2 } }

/// (材質寬, 材質高, 有效比例)
pub fn shape(w: u32, h: u32) -> (u32, u32, (f32, f32)) {
    let s = scale(w, h);
    let (tw, th) = ((w.div_ceil(4) * 4 / s).next_multiple_of(4), (h.div_ceil(4) * 4 / s).next_multiple_of(4));
    (tw, th, (w as f32 / s as f32 / tw as f32, h as f32 / s as f32 / th as f32))
}

/// 檔案內容有變（大小或修改時間）就會對到不同的順播檔
fn file_for(dir: &Path, c: &Clip) -> Option<PathBuf> {
    let m = std::fs::metadata(&c.path).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (std::path::absolute(&c.path).ok()?, m.len(), m.modified().ok()?, c.samples.len()).hash(&mut h);
    Some(dir.join(format!("{:016x}.hsp", h.finish())))
}

pub fn load(dir: &Path, c: &Clip) -> Option<Proxy> {
    let path = file_for(dir, c)?;
    let f = File::open(&path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut foot = [0; FOOT];
    read_at(&f, &mut foot, len.checked_sub(FOOT as u64)?).ok()?;
    let u = |p: usize| u32::from_le_bytes(foot[p..p + 4].try_into().unwrap());
    if &foot[..8] != MAGIC || u(8) as usize != c.samples.len() { return None }
    let mut t = vec![0; c.samples.len() * ROW];
    let at = len.checked_sub((FOOT + t.len()) as u64)?;
    read_at(&f, &mut t, at).ok()?;
    let (mut index, mut stats) = (vec![], vec![]);
    for r in t.chunks_exact(ROW) {
        index.push((u64::from_le_bytes(r[..8].try_into().unwrap()), u32::from_le_bytes(r[8..12].try_into().unwrap())));
        stats.push(Stat { hash: u64::from_le_bytes(r[12..20].try_into().unwrap()), luma: f32::from_le_bytes(r[20..24].try_into().unwrap()), black: r[24] == 1, broken: r[25] & 1 == 1, clear: (r[25] & 4 != 0).then_some(r[25] & 2 != 0) });
    }
    let f32_ = |p| f32::from_bits(u(p));
    Some(Proxy { path, size: (u(12), u(16)), crop: (f32_(20), f32_(24)), index, stats })
}

pub struct Writer { out: BufWriter<File>, tmp: PathBuf, path: PathBuf, at: u64, index: Vec<(u64, u32)>, done: bool }

impl Writer {
    pub fn new(dir: &Path, c: &Clip) -> Res<Writer> {
        let e = |e: std::io::Error| format!("無法建立順播檔：{e}");
        std::fs::create_dir_all(dir).map_err(e)?;
        let path = file_for(dir, c).ok_or("無法建立順播檔")?;
        let tmp = path.with_extension("part");
        Ok(Writer { out: BufWriter::with_capacity(4 << 20, File::create(&tmp).map_err(e)?), tmp, path, at: 0, index: vec![(0, 0); c.samples.len()], done: false })
    }
    pub fn put(&mut self, i: usize, data: &[u8]) -> std::io::Result<()> {
        self.out.write_all(data)?;
        self.index[i] = (self.at, data.len() as u32);
        self.at += data.len() as u64;
        Ok(())
    }
    pub fn finish(mut self, c: &Clip, stats: &[Stat]) -> std::io::Result<()> {
        for (&(o, n), s) in self.index.iter().zip(stats) {
            let mut r = [0; ROW];
            r[..8].copy_from_slice(&o.to_le_bytes());
            r[8..12].copy_from_slice(&n.to_le_bytes());
            r[12..20].copy_from_slice(&s.hash.to_le_bytes());
            r[20..24].copy_from_slice(&s.luma.to_le_bytes());
            r[24] = s.black as u8;
            r[25] = s.broken as u8 | s.clear.map_or(0, |c| 4 | (c as u8) << 1);
            self.out.write_all(&r)?;
        }
        let (w, h, k) = shape(c.width, c.height);
        self.out.write_all(MAGIC)?;
        for v in [self.index.len() as u32, w, h, k.0.to_bits(), k.1.to_bits()] { self.out.write_all(&v.to_le_bytes())? }
        self.out.flush()?;
        std::fs::rename(&self.tmp, &self.path)?;
        self.done = true;
        Ok(())
    }
}
impl Drop for Writer {
    fn drop(&mut self) { if !self.done { let _ = std::fs::remove_file(&self.tmp); } }
}

/// 順播檔總大小；`clear` 時一併刪除（只動自己產生的檔案）
pub fn usage(dir: &Path, clear: bool) -> u64 {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "hsp" || (clear && x == "part"))).map(|e| {
        let n = e.metadata().map_or(0, |m| m.len());
        if clear && std::fs::remove_file(e.path()).is_ok() { 0 } else { n }
    }).sum()
}

fn rgb565(c: u16) -> [i32; 3] {
    let (r, g, b) = ((c >> 11) as i32, (c >> 5 & 63) as i32, (c & 31) as i32);
    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
}

/// BC4 區塊的 8 個值
fn ramp(b: &[u8]) -> [i32; 8] {
    let (a, c) = (b[0] as i32, b[1] as i32);
    let mut r = [a, c, 0, 0, 0, 0, 0, 255];
    if a > c { for i in 1..7 { r[i as usize + 1] = ((7 - i) * a + i * c) / 7 } }
    else { for i in 1..5 { r[i as usize + 1] = ((5 - i) * a + i * c) / 5 } }
    r
}

/// 每個區塊取 n×n 個平均色（n=1 或 2），回傳 RGB
fn shrink(planes: &[(Tex, Vec<u8>)], bw: usize, bh: usize, n: usize) -> Option<Vec<[u8; 3]>> {
    let (tex, d) = planes.first()?;
    let extra = planes.get(1).map(|p| &p.1);
    let w = bw * n;
    let mut out = vec![[0u8; 3]; w * bh * n];
    // 每個取樣點涵蓋的像素編號
    let cells: Vec<Vec<usize>> = (0..n * n).map(|c| (0..16).filter(|p| (p % 4) * n / 4 == c % n && (p / 4) * n / 4 == c / n).collect()).collect();
    let area: Vec<u32> = cells.iter().map(|c| c.iter().map(|p| 1 << (p * 2)).sum()).collect();
    let count = (16 / (n * n)) as i32;
    for i in 0..bw * bh {
        let (color, alpha) = match tex {
            Tex::Dxt1 => (Some(&d[i * 8..i * 8 + 8]), None),
            Tex::Dxt5 | Tex::Dxt4 | Tex::YCoCg => (Some(&d[i * 16 + 8..i * 16 + 16]), Some(&d[i * 16..i * 16 + 8])),
            Tex::Alpha => (None, Some(&d[i * 8..i * 8 + 8])),
            Tex::Bc7 | Tex::Rgba => return None,
        };
        let mask = extra.map(|e| &e[i * 8..i * 8 + 8]);
        let (mut pal, mut bits) = ([[255i32; 3]; 4], 0u32);
        if let Some(b) = color {
            let (c0, c1) = (u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]]));
            (pal[0], pal[1]) = (rgb565(c0), rgb565(c1));
            for k in 0..3 {
                let (x, y) = (pal[0][k], pal[1][k]);
                (pal[2][k], pal[3][k]) = if *tex == Tex::Dxt1 && c0 <= c1 { ((x + y) / 2, 0) } else { ((2 * x + y) / 3, (x + 2 * y) / 3) };
            }
            bits = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        }
        let mean = |b: &[u8], cell: &[usize]| {
            let x = u64::from_le_bytes(b[..8].try_into().unwrap()) >> 16;
            if x == 0 { return b[0] as i32 }
            // 常見的全不透明：兩端相同且沒有用到特殊值（索引 6、7）
            if b[0] == b[1] && x >> 1 & x >> 2 & 0x2492_4924_9249 == 0 { return b[0] as i32 }
            let r = ramp(b);
            cell.iter().map(|p| r[(x >> (p * 3) & 7) as usize]).sum::<i32>() / count
        };
        // 每種色彩索引出現在哪些像素
        let (lo, hi) = (bits & 0x5555_5555, bits >> 1 & 0x5555_5555);
        let hit = [!(lo | hi) & 0x5555_5555, lo & !hi, hi & !lo, lo & hi];
        for (c, cell) in cells.iter().enumerate() {
            let mut v = [0i32; 3];
            for (q, h) in pal.iter().zip(hit) { let n = (h & area[c]).count_ones() as i32; for k in 0..3 { v[k] += q[k] * n } }
            for x in &mut v { *x /= count }
            let a = alpha.map_or(255, |a| mean(a, cell));
            if *tex == Tex::YCoCg {
                let s = v[2] as f32 / 8. + 1.;
                let (co, cg, y) = ((v[0] as f32 - 128.) / s, (v[1] as f32 - 128.) / s, a as f32);
                v = [y + co - cg, y + cg, y - co - cg].map(|x| x.clamp(0., 255.) as i32);
            } else if a < 255 && *tex != Tex::Dxt4 {
                for x in &mut v { *x = *x * a / 255 }
            }
            if let Some(m) = mask { let m = mean(m, cell); for x in &mut v { *x = *x * m / 255 } }
            out[(i / bw * n + c / n) * w + i % bw * n + c % n] = v.map(|x| x as u8);
        }
    }
    Some(out)
}

fn encode(px: &[[u8; 3]], w: usize, h: usize, tw: usize, th: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(tw * th / 2);
    for by in 0..th / 4 {
        for bx in 0..tw / 4 {
            let mut b = [[0i32; 3]; 16];
            let (mut lo, mut hi) = ([255; 3], [0; 3]);
            for (i, o) in b.iter_mut().enumerate() {
                let p = px[(by * 4 + i / 4).min(h - 1) * w + (bx * 4 + i % 4).min(w - 1)];
                for k in 0..3 { o[k] = p[k] as i32; lo[k] = o[k].min(lo[k]); hi[k] = o[k].max(hi[k]) }
            }
            // 色彩軸：以變化最大的通道為準，反向變化的通道交換端點
            let m = (0..3).max_by_key(|&k| hi[k] - lo[k]).unwrap();
            for k in 0..3 {
                let cov: i32 = b.iter().map(|p| (2 * p[m] - lo[m] - hi[m]) * (2 * p[k] - lo[k] - hi[k])).sum();
                if cov < 0 { std::mem::swap(&mut lo[k], &mut hi[k]) }
            }
            let pack = |c: [i32; 3]| ((c[0] * 31 + 127) / 255) as u16 * 2048 + ((c[1] * 63 + 127) / 255) as u16 * 32 + ((c[2] * 31 + 127) / 255) as u16;
            let (mut c0, mut c1) = (pack(hi), pack(lo));
            if c0 < c1 { std::mem::swap(&mut c0, &mut c1) }
            let (e0, e1) = (rgb565(c0), rgb565(c1));
            let dir = [e0[0] - e1[0], e0[1] - e1[1], e0[2] - e1[2]];
            let len: i32 = dir.iter().map(|x| x * x).sum();
            let mut bits = 0u32;
            if len > 0 {
                for (i, p) in b.iter().enumerate() {
                    let t = ((0..3).map(|k| (p[k] - e1[k]) * dir[k]).sum::<i32>() * 6 / len).clamp(0, 6);
                    bits |= [1u32, 3, 3, 2, 2, 0, 0][t as usize] << (i * 2);
                }
            }
            out.extend(c0.to_le_bytes());
            out.extend(c1.to_le_bytes());
            out.extend(bits.to_le_bytes());
        }
    }
    out
}

/// 一格原始材質 -> 壓縮後的順播資料；BC7 不支援時回傳 None
pub fn make(planes: &[(Tex, Vec<u8>)], w: u32, h: u32) -> Option<Vec<u8>> {
    let (bw, bh) = (w.div_ceil(4) as usize, h.div_ceil(4) as usize);
    let n = 4 / scale(w, h) as usize;
    let (tw, th, _) = shape(w, h);
    let px = shrink(planes, bw, bh, n)?;
    snap::raw::Encoder::new().compress_vec(&encode(&px, bw * n, bh * n, tw as usize, th as usize)).ok()
}

/// ffmpeg 解出、已縮小的 RGB -> 順播資料
pub fn make_rgb(px: &[[u8; 3]], w: usize, h: usize, c: &Clip) -> Option<Vec<u8>> {
    let (tw, th, _) = shape(c.width, c.height);
    snap::raw::Encoder::new().compress_vec(&encode(px, w, h, tw as usize, th as usize)).ok()
}

pub fn unpack(data: &[u8], size: (u32, u32), take: impl FnOnce(usize) -> Vec<u8>) -> Res<Vec<u8>> {
    let mut v = take((size.0 * size.1 / 2) as usize);
    match snap::raw::Decoder::new().decompress(data, &mut v) {
        Ok(n) if n == v.len() => Ok(v),
        _ => Err("順播檔損壞".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 與 ffmpeg 比對：HAP_PROXY_DIR 內每支 x.mov 旁要有第 0 格的 x.mov.rgba（與材質同尺寸）
    #[test]
    #[ignore]
    fn matches_ffmpeg() {
        for e in std::fs::read_dir(std::env::var("HAP_PROXY_DIR").unwrap()).unwrap().flatten() {
            let Ok(raw) = std::fs::read(format!("{}.rgba", e.path().display())) else { continue };
            let c = Clip::open(&e.path()).unwrap();
            let mut b = vec![0; c.samples[0].1 as usize];
            read_at(&c.file, &mut b, c.samples[0].0).unwrap();
            let planes = crate::hap::decode(&b, c.width, c.height, |n| vec![0; n]).unwrap();
            let (w, h, _) = shape(c.width, c.height);
            let small = unpack(&make(&planes, c.width, c.height).unwrap(), (w, h), |n| vec![0; n]).unwrap();
            // 兩邊都平均成 1/2 順播尺寸再比
            let got = shrink(&[(Tex::Dxt1, small)], w as usize / 4, h as usize / 4, 2).unwrap();
            let k = 2 * scale(c.width, c.height) as usize;
            let (gw, fw, fh) = (w as usize / 2, c.width.next_multiple_of(4) as usize, c.height.next_multiple_of(4) as usize);
            let (mut sum, mut n) = (0f64, 0f64);
            for y in 0..fh / k { for x in 0..fw / k { for q in 0..3 {
                let mut v = 0f64;
                for j in 0..k * k { let p = ((y * k + j / k) * fw + x * k + j % k) * 4; v += raw[p + q] as f64 * raw[p + 3] as f64 / 255. }
                sum += (v / (k * k) as f64 - got[y * gw + x][q] as f64).powi(2);
                n += 1.;
            } } }
            let db = 10. * (65025. / (sum / n).max(1e-9)).log10();
            println!("{} {}x{} -> {w}x{h} PSNR {db:.1} dB", e.path().file_name().unwrap().to_string_lossy(), c.width, c.height);
            assert!(db > 30.);
        }
    }

    /// 各步驟單執行緒速度：HAP_SPEED 指定一支影片
    #[test]
    #[ignore]
    fn speed() {
        let c = Clip::open(Path::new(&std::env::var("HAP_SPEED").unwrap())).unwrap();
        let mut b = vec![0; c.samples[1].1 as usize];
        let mut t = std::time::Instant::now();
        let mut lap = |n: &str| { println!("{n} {:.1} ms", t.elapsed().as_secs_f64() * 1000.); t = std::time::Instant::now() };
        read_at(&c.file, &mut b, c.samples[1].0).unwrap(); lap("讀取");
        crate::check::hash(&b); lap("雜湊");
        let mut keep = vec![];
        for _ in 0..2 { keep = crate::hap::decode(&b, c.width, c.height, |n| { let mut v = keep.pop().map_or(vec![], |p: (Tex, Vec<u8>)| p.1); v.resize(n, 0); v }).unwrap(); lap("解壓"); }
        crate::hap::darkness(&keep, 20); lap("黑畫面");
        let n = 4 / scale(c.width, c.height) as usize;
        let px = shrink(&keep, c.width.div_ceil(4) as usize, c.height.div_ceil(4) as usize, n).unwrap(); lap("縮小");
        let (w, h, _) = shape(c.width, c.height);
        let e = encode(&px, c.width.div_ceil(4) as usize * n, c.height.div_ceil(4) as usize * n, w as usize, h as usize); lap("編碼");
        snap::raw::Encoder::new().compress_vec(&e).unwrap(); lap("壓縮");
    }
}
