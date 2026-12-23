//! Resolume DXV3 一般畫質（DXT1／DXT5）解壓縮。解出來的材質直接交給顯示卡。
//!
//! Ported from FFmpeg libavcodec/dxv.c
//! Copyright (C) 2015 Vittorio Giovara, 2015 Tom Butterworth, 2018 Paul B Mahol
//! This file is licensed under the GNU Lesser General Public License 2.1 or later.
use crate::hap::{Res, Tex};

const BAD: &str = "影格資料損壞";

/// 檔頭標記：(材質, 是否帶 Alpha)；高畫質版（YCG6／YG10）沒有直接對應的材質
pub fn kind(head: &[u8]) -> Option<(Option<Tex>, bool)> {
    match head.get(..4)? {
        b"1TXD" => Some((Some(Tex::Dxt1), false)),
        b"5TXD" => Some((Some(Tex::Dxt4), true)),
        b"6GCY" => Some((None, false)),
        b"01GY" => Some((None, true)),
        _ => None,
    }
}

struct In<'a> { b: &'a [u8], p: usize, value: u32, state: u32 }
impl In<'_> {
    fn get<const N: usize>(&mut self) -> Res<[u8; N]> {
        let r = self.b.get(self.p..self.p + N).ok_or(BAD)?;
        self.p += N;
        Ok(r.try_into().unwrap())
    }
    fn u8(&mut self) -> Res<usize> { Ok(self.get::<1>()?[0] as usize) }
    fn u16(&mut self) -> Res<usize> { Ok(u16::from_le_bytes(self.get()?) as usize) }
    fn u32(&mut self) -> Res<u32> { Ok(u32::from_le_bytes(self.get()?)) }
    fn op(&mut self) -> Res<u32> {
        if self.state == 0 { self.value = self.u32()?; self.state = 16 }
        let op = self.value & 3;
        self.value >>= 2;
        self.state -= 1;
        Ok(op)
    }
    /// 往回參照的距離；None 表示讀新資料。x 為一個材質區塊的字數
    fn back(&mut self, x: usize) -> Res<Option<usize>> {
        Ok(match self.op()? { 0 => None, 1 => Some(x), 2 => Some((self.u8()? + 2) * x), _ => Some((self.u16()? + 0x102) * x) })
    }
    fn long(&mut self) -> Res<usize> {
        let mut n = self.u8()?;
        if n == 255 { loop { let v = self.u16()?; n += v; if v != 0xFFFF { break } } }
        Ok(n)
    }
}

struct Out<'a> { b: &'a mut [u8], pos: usize }
impl Out<'_> {
    fn room(&self) -> usize { self.b.len() / 4 - self.pos }
    fn put(&mut self, v: [u8; 4]) -> Res<()> {
        self.b.get_mut(self.pos * 4..self.pos * 4 + 4).ok_or(BAD)?.copy_from_slice(&v);
        self.pos += 1;
        Ok(())
    }
    fn copy(&mut self, back: usize, n: usize) -> Res<()> {
        if back > self.pos { return Err(BAD.into()) }
        let (a, e) = ((self.pos - back) * 4, (self.pos + n) * 4);
        if e > self.b.len() { return Err(BAD.into()) }
        if back >= n { self.b.copy_within(a..a + n * 4, self.pos * 4) } else {
            for i in self.pos * 4..e { self.b[i] = self.b[i - back * 4] }
        }
        self.pos += n;
        Ok(())
    }
    fn one(&mut self, s: &mut In, back: Option<usize>) -> Res<()> {
        match back { Some(b) => self.copy(b, 1), None => { let v = s.get()?; self.put(v) } }
    }
    /// 一般的兩個字：整組參照，或各自決定
    fn pair(&mut self, s: &mut In, x: usize) -> Res<()> {
        if let Some(b) = s.back(x)? { return self.copy(b, 2) }
        for _ in 0..2 { let b = s.back(x)?; self.one(s, b)? }
        Ok(())
    }
}

pub fn decode(packet: &[u8], w: u32, h: u32, mut take: impl FnMut(usize) -> Vec<u8>) -> Res<Vec<(Tex, Vec<u8>)>> {
    let (Some(tex), _) = kind(packet).ok_or(BAD)? else { return Err("不支援的 DXV 格式".into()) };
    let raw = *packet.get(6).ok_or(BAD)? != 0;
    let size = u32::from_le_bytes(packet.get(8..12).ok_or(BAD)?.try_into().unwrap()) as usize;
    let body = &packet[12..];
    if size > body.len() { return Err(BAD.into()) }
    let mut data = take(tex.size(w, h));
    if raw {
        let n = data.len();
        data.copy_from_slice(body.get(..n).ok_or(BAD)?);
        return Ok(vec![(tex, data)]);
    }
    let mut s = In { b: body, p: 0, value: 0, state: 0 };
    let mut o = Out { b: &mut data, pos: 0 };
    let x = if tex == Tex::Dxt1 { 2 } else { 4 };
    for _ in 0..x { let v = s.get()?; o.put(v)? }
    if x == 2 {
        while o.room() >= 2 { o.pair(&mut s, 2)? }
    } else {
        let mut run = 0;
        while o.room() >= 2 {
            if run > 0 { run -= 1; o.copy(4, 2)? } else {
                match s.op()? {
                    0 => { let n = (s.long()? + 1).min(o.room() / 4); o.copy(4, n * 4)?; continue }
                    1 => { run = s.long()?; o.copy(4, 2)? }
                    2 => { let b = 8 + 4 * s.u16()?; o.copy(b, 2)? }
                    _ => for _ in 0..2 { let v = s.get()?; o.put(v)? }
                }
            }
            if o.room() < 2 { return Err(BAD.into()) }
            o.pair(&mut s, 4)?;
        }
    }
    Ok(vec![(tex, data)])
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 依解碼規則產生隨機但合法的 DXT5 資料，寫成檔案給 ffmpeg 解來比對（見 scripts 說明）
    pub fn random_dxt5(words: usize, seed: &mut u64) -> Vec<u8> {
        let mut r = |n: usize| { *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); ((*seed >> 33) as usize) % n };
        // op 每 16 個一組放在 32 位元裡，位置在第一次用到時保留
        let (mut out, mut at, mut used) = (vec![0u8; 0], 0usize, 16);
        let mut op = |out: &mut Vec<u8>, v: u32| {
            if used == 16 { at = out.len(); out.extend([0; 4]); used = 0 }
            let w = u32::from_le_bytes(out[at..at + 4].try_into().unwrap()) | v << (used * 2);
            out[at..at + 4].copy_from_slice(&w.to_le_bytes());
            used += 1;
        };
        for _ in 0..16 { out.push(r(256) as u8) }
        let (mut pos, mut run) = (4, 0);
        let long = |out: &mut Vec<u8>, n: usize| if n < 255 { out.push(n as u8) } else { out.push(255); out.extend(((n - 255) as u16).to_le_bytes()) };
        while pos + 2 <= words {
            if run > 0 { run -= 1; pos += 2 } else {
                match r(4) {
                    0 => { let n = r(300); op(&mut out, 0); long(&mut out, n); pos += (n + 1).min((words - pos) / 4) * 4; continue }
                    1 => { run = r(280); op(&mut out, 1); long(&mut out, run); pos += 2 }
                    2 if pos >= 8 => { op(&mut out, 2); let k = r(((pos - 8) / 4 + 1).min(65536)); out.extend((k as u16).to_le_bytes()); pos += 2 }
                    _ => { op(&mut out, 3); for _ in 0..8 { out.push(r(256) as u8) } pos += 2 }
                }
            }
            let mut back = |out: &mut Vec<u8>, pos: usize| match r(4) {
                1 => { op(out, 1); true }
                2 if pos >= 8 => { op(out, 2); out.push(r((pos / 4 - 1).min(256)) as u8); true }
                3 if pos >= 0x102 * 4 => { op(out, 3); out.extend((r((pos / 4 - 0x101).min(65536)) as u16).to_le_bytes()); true }
                _ => { op(out, 0); false }
            };
            if !back(&mut out, pos) {
                for i in 0..2 { if !back(&mut out, pos + i) { for _ in 0..4 { out.push((pos * 31 + i * 7) as u8) } } }
            }
            pos += 2;
        }
        let mut p = b"5TXD".to_vec();
        p.extend([4, 0, 0, 0]);
        p.extend((out.len() as u32).to_le_bytes());
        p.extend(out);
        p
    }

    /// 寫出隨機 DXT5 影格（x.pkt）與我們解出的材質（x.raw，以未壓縮影格表示），由外部交給 ffmpeg 各解一次比對。
    /// 另外把 HAP_DXV_DIR 內 small.mov 的 DXT1 影格做同樣處理
    #[test]
    #[ignore]
    fn write_for_ffmpeg() {
        let dir = std::path::PathBuf::from(std::env::var("HAP_DXV_DIR").unwrap());
        let dump = |name: &str, packets: Vec<Vec<u8>>, w, h| {
            let (mut a, mut b) = (vec![], vec![]);
            for p in &packets {
                let data = decode(p, w, h, |n| vec![0; n]).unwrap().remove(0).1;
                assert!(decode(&p[..p.len() - 9], w, h, |n| vec![0; n]).is_err());
                let mut raw = p[..4].to_vec();
                raw.extend([4, 0, 1, 0]);
                raw.extend((data.len() as u32).to_le_bytes());
                raw.extend(data);
                for (o, p) in [(&mut a, p), (&mut b, &raw)] { o.extend((p.len() as u32).to_le_bytes()); o.extend(p) }
            }
            std::fs::write(dir.join(format!("{name}.pkt")), a).unwrap();
            std::fs::write(dir.join(format!("{name}.raw")), b).unwrap();
        };
        let mut seed = 7;
        dump("dxt5", (0..15).map(|_| random_dxt5(256 * 128 / 4, &mut seed)).collect(), 256, 128);
        let c = crate::hap::Clip::open(&dir.join("small.mov")).unwrap();
        assert_eq!((c.kind, c.alpha), (crate::hap::Kind::Dxv, false));
        dump("dxt1", c.samples.iter().map(|&(o, n)| { let mut b = vec![0; n as usize]; crate::hap::read_at(&c.file, &mut b, o).unwrap(); b }).collect(), 256, 128);
    }
}
