//! 聲音：整軌解碼到記憶體，由音效裝置播放並提供時間給影像同步。
use crate::hap::{read_at, Clip, Pcm, Res, Sound};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{Arc, Mutex};
use symphonia_core::audio::SampleBuffer;
use symphonia_core::codecs::{CodecParameters, Decoder, DecoderOptions, CODEC_TYPE_AAC};
use symphonia_core::formats::Packet;

/// 立體聲 i16
pub struct Track { pub data: Vec<[i16; 2]>, pub rate: u32 }

fn stereo(v: &[f32], ch: usize, out: &mut Vec<[i16; 2]>) {
    let q = |x: f32| (x.clamp(-1., 1.) * 32767.) as i16;
    out.extend(v.chunks_exact(ch).map(|f| [q(f[0]), q(f[(ch > 1) as usize])]));
}

pub fn load(c: &Clip) -> Res<Track> { decode(c, usize::MAX) }

/// `limit`：最多讀幾段（平均分布），用於抽查
fn decode(c: &Clip, limit: usize) -> Res<Track> {
    let file = std::fs::File::open(&c.path).map_err(|e| format!("聲音讀取失敗：{e}"))?;
    let a = c.audio.as_ref().ok_or("沒有聲音軌")?;
    let (mut data, mut buf, mut f) = (vec![], Vec::<u8>::new(), vec![]);
    let mut aac = match &a.sound {
        Sound::Other(x) => return Err(format!("不支援的聲音格式 {x}")),
        Sound::Pcm(_) => None,
        Sound::Aac(asc) => {
            let mut p = CodecParameters::new();
            p.for_codec(CODEC_TYPE_AAC).with_sample_rate(a.rate).with_extra_data(asc.clone().into());
            Some(symphonia_codec_aac::AacDecoder::try_new(&p, &DecoderOptions::default()).map_err(|e| format!("聲音無法解碼：{e}"))?)
        }
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let step = if limit == usize::MAX { 1 } else { a.parts.len().div_ceil(limit).max(1) };
    let parts: Vec<_> = a.parts.iter().step_by(step).copied().collect();
    let (mut win, mut at) = (Vec::<u8>::new(), 0u64);
    for (i, &(off, n)) in parts.iter().enumerate() {
        if off < at || off + n as u64 > at + win.len() as u64 {
            // 後面幾段很近時一次讀一大塊，避免數千次零碎讀取
            const BIG: u64 = 4 << 20;
            let near = parts.get(i + 4).is_some_and(|p| p.0 > off && p.0 - off < BIG);
            let size = if near { BIG.max(n as u64).min(len.saturating_sub(off)).max(n as u64) } else { n as u64 };
            win.resize(size as usize, 0);
            at = off;
            read_at(&file, &mut win, off).map_err(|e| format!("聲音讀取失敗：{e}"))?;
        }
        buf.clear();
        buf.extend_from_slice(&win[(off - at) as usize..][..n as usize]);
        match (&a.sound, &mut aac) {
            (Sound::Pcm(k), _) => {
                f.clear();
                f.extend(buf.chunks_exact(k.bytes()).map(|b| match k {
                    Pcm::I16Le => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.,
                    Pcm::I16Be => i16::from_be_bytes([b[0], b[1]]) as f32 / 32768.,
                    Pcm::I24Le => i32::from_le_bytes([0, b[0], b[1], b[2]]) as f32 / 2147483648.,
                    Pcm::I24Be => i32::from_be_bytes([b[0], b[1], b[2], 0]) as f32 / 2147483648.,
                    Pcm::I32Le => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2147483648.,
                    Pcm::I32Be => i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2147483648.,
                    Pcm::F32Le => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    Pcm::F32Be => f32::from_be_bytes([b[0], b[1], b[2], b[3]]),
                }));
                stereo(&f, a.channels, &mut data);
            }
            (_, Some(d)) => match d.decode(&Packet::new_from_slice(0, 0, 0, &buf)) {
                Ok(x) => {
                    let spec = *x.spec();
                    let mut s = SampleBuffer::<f32>::new(x.capacity() as u64, spec);
                    s.copy_interleaved_ref(x);
                    stereo(s.samples(), spec.channels.count().max(1), &mut data);
                }
                Err(_) => data.extend([[0; 2]; 1024]), // 壞掉的一段以靜音代替，保持同步
            },
            _ => unreachable!(),
        }
    }
    if step == 1 { data.drain(..a.skip.min(data.len())); }
    Ok(Track { data, rate: a.rate })
}

/// 最大音量（0-1），用來找出「有聲音軌但其實沒聲音」
pub fn sample_peak(c: &Clip) -> Option<f32> {
    let t = decode(c, 200).ok()?;
    Some(t.data.iter().flatten().map(|x| x.unsigned_abs()).max().unwrap_or(0) as f32 / 32768.)
}

struct Mix { track: Option<Arc<Track>>, pos: f64, on: bool, volume: f32, delay: f64 }

impl Mix {
    /// 填滿一段輸出；pos 為秒
    fn fill(&mut self, out: &mut [f32], ch: usize, rate: f64) {
        for o in out.chunks_exact_mut(ch) {
            let mut v = [0f32; 2];
            if self.on {
                if let Some(t) = &self.track {
                    let p = self.pos * t.rate as f64;
                    let (i, k) = (p as usize, p.fract() as f32);
                    if let (Some(a), Some(b)) = (t.data.get(i), t.data.get(i + 1).or(t.data.get(i))) {
                        for c in 0..2 { v[c] = (a[c] as f32 * (1. - k) + b[c] as f32 * k) / 32768. * self.volume }
                    }
                }
                self.pos += 1. / rate;
            }
            o.fill(0.);
            if ch == 1 { o[0] = (v[0] + v[1]) / 2. } else { o[..2].copy_from_slice(&v) }
        }
    }
}

pub struct Speaker { mix: Arc<Mutex<Mix>>, stream: cpal::Stream }

impl Speaker {
    pub fn open() -> Res<Speaker> {
        let dev = cpal::default_host().default_output_device().ok_or("找不到音效裝置")?;
        let cfg = dev.default_output_config().map_err(|e| format!("音效裝置無法使用：{e}"))?;
        let mix = Arc::new(Mutex::new(Mix { track: None, pos: 0., on: false, volume: 0.8, delay: 0. }));
        let (ch, rate) = (cfg.channels() as usize, cfg.sample_rate().0 as f64);
        fn build<T: cpal::SizedSample + cpal::FromSample<f32>>(dev: &cpal::Device, cfg: &cpal::StreamConfig, mix: Arc<Mutex<Mix>>, ch: usize, rate: f64) -> Result<cpal::Stream, cpal::BuildStreamError> {
            let mut tmp = vec![];
            dev.build_output_stream(cfg, move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
                tmp.resize(out.len(), 0.);
                let mut m = mix.lock().unwrap();
                let t = info.timestamp();
                m.delay = t.playback.duration_since(&t.callback).map_or(0., |d| d.as_secs_f64().min(0.3));
                m.fill(&mut tmp, ch, rate);
                for (o, v) in out.iter_mut().zip(&tmp) { *o = T::from_sample(*v) }
            }, |_| {}, None)
        }
        let c = cfg.config();
        let stream = match cfg.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&dev, &c, mix.clone(), ch, rate),
            cpal::SampleFormat::I16 => build::<i16>(&dev, &c, mix.clone(), ch, rate),
            cpal::SampleFormat::I32 => build::<i32>(&dev, &c, mix.clone(), ch, rate),
            f => return Err(format!("音效裝置格式 {f} 不支援")),
        }.map_err(|e| format!("音效裝置無法使用：{e}"))?;
        stream.play().map_err(|e| format!("音效裝置無法使用：{e}"))?;
        Ok(Speaker { mix, stream })
    }
    pub fn set_track(&self, t: Option<Arc<Track>>) { self.mix.lock().unwrap().track = t; let _ = self.stream.play(); }
    pub fn set_volume(&self, v: f32) { self.mix.lock().unwrap().volume = v }
    pub fn run(&self, on: bool) { self.mix.lock().unwrap().on = on }
    pub fn seek(&self, sec: f64) { self.mix.lock().unwrap().pos = sec }
    /// 目前「聽到」的位置
    pub fn position(&self) -> Option<f64> {
        let m = self.mix.lock().unwrap();
        m.track.as_ref().map(|_| (m.pos - m.delay).max(0.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mix_advances_and_resamples() {
        let t = Track { data: (0..100).map(|i| [i * 100, -i * 100]).collect(), rate: 24000 };
        let mut m = Mix { track: Some(Arc::new(t)), pos: 0., on: true, volume: 1., delay: 0. };
        let mut out = vec![9.; 40];
        m.fill(&mut out, 4, 48000.);
        assert!((out[4] - 50. / 32768.).abs() < 1e-6 && (out[5] + 50. / 32768.).abs() < 1e-6 && out[6] == 0.);
        assert!((m.pos - 10. / 48000.).abs() < 1e-9);
        m.on = false;
        m.fill(&mut out, 4, 48000.);
        assert!(out.iter().all(|&x| x == 0.) && (m.pos - 10. / 48000.).abs() < 1e-9);
    }

    /// 與 ffmpeg 解碼結果比對：HAP_TEST_DIR 內每支 x.mov 旁要有 x.mov.raw（s16le 立體聲）
    #[test]
    #[ignore]
    fn matches_ffmpeg() {
        for e in std::fs::read_dir(std::env::var("HAP_TEST_DIR").unwrap()).unwrap().flatten() {
            let Ok(raw) = std::fs::read(format!("{}.raw", e.path().display())) else { continue };
            let t = load(&Clip::open(&e.path()).unwrap()).unwrap();
            let r: Vec<i16> = raw.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            let n = (r.len() / 2).min(t.data.len());
            let worst = (0..n).map(|i| (r[i * 2] as i32 - t.data[i][0] as i32).abs()).max().unwrap();
            println!("{} {} / {} 最大誤差 {worst}", e.path().display(), t.data.len(), r.len() / 2);
            assert!(n > 60000 && worst < 40 && t.data.len().abs_diff(r.len() / 2) < 2100);
        }
    }
}
