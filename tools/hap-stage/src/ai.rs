//! 內建的小型認字 AI（PaddleOCR PP-OCRv3 mobile，Apache-2.0），完全在本機執行，不連網路。
//! 用來讀 output 圖上寫的螢幕名稱與像素尺寸。
use crate::hap::Res;
use rten::{Model, NodeId};
use rten_tensor::prelude::*;
use rten_tensor::NdTensor;
use std::sync::OnceLock;

static DET: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/det.onnx"));
static REC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rec.onnx"));
static WORDS: &str = include_str!(concat!(env!("OUT_DIR"), "/words.txt"));

pub struct Reader { det: Model, rec: Model, words: Vec<&'static str> }

/// 一行字：內容、把握度、在圖上的範圍（左、上、右、下，像素）
#[derive(Clone, Debug)]
pub struct Text { pub text: String, pub sure: f32, pub at: [f32; 4] }

/// 沒有把模型包進來的版本回傳 None，其他功能照常
pub fn reader() -> Option<&'static Reader> {
    static R: OnceLock<Option<Reader>> = OnceLock::new();
    R.get_or_init(|| {
        if DET.is_empty() || REC.is_empty() { return None }
        let load = |b: &'static [u8]| Model::load_static_slice(b).map_err(|e| eprintln!("認字模型：{e}")).ok();
        Some(Reader { det: load(DET)?, rec: load(REC)?, words: WORDS.lines().collect() })
    }).as_ref()
}

fn infer(m: &Model, t: NdTensor<f32, 4>) -> Res<(Vec<usize>, Vec<f32>)> {
    let (i, o): (NodeId, NodeId) = (m.input_ids()[0], m.output_ids()[0]);
    let [r] = m.run_n(vec![(i, t.into())], [o], None).map_err(|e| format!("認字失敗：{e}"))?;
    let t: rten_tensor::Tensor<f32> = r.try_into().map_err(|_| "認字失敗")?;
    Ok((t.shape().to_vec(), t.to_vec()))
}

/// 轉成網路要的格式：BGR、通道在前
fn tensor(p: &image::RgbImage, mean: [f32; 3], std: [f32; 3]) -> NdTensor<f32, 4> {
    let (w, h) = (p.width() as usize, p.height() as usize);
    let mut v = Vec::with_capacity(w * h * 3);
    for c in 0..3 { v.extend(p.pixels().map(|q| (q[2 - c] as f32 / 255. - mean[c]) / std[c])) }
    NdTensor::from_data([1, 3, h, w], v)
}

impl Reader {
    pub fn read(&self, pic: &image::RgbImage, long: f32) -> Res<Vec<Text>> {
        use image::imageops::{crop_imm, resize, FilterType::Triangle};
        // 太小的字認不出來，所以小圖放大到長邊 long（一般 960）
        let k = long / pic.width().max(pic.height()) as f32;
        let side = |x: u32| ((x as f32 * k / 32.).round() as u32).max(1) * 32;
        let (w, h) = (side(pic.width()), side(pic.height()));
        let (_, map) = infer(&self.det, tensor(&resize(pic, w, h, Triangle), [0.485, 0.456, 0.406], [0.229, 0.224, 0.225]))?;
        let (w, h) = (w as usize, h as usize);
        if map.len() != w * h { return Err("認字失敗".into()) }
        let (sx, sy) = (pic.width() as f32 / w as f32, pic.height() as f32 / h as f32);
        let mut out = vec![];
        // 屏名和尺寸是大字；圖上字很多時，太小的略過
        let mut all = crate::auto::blobs(w, h, |i| map[i] > 0.3);
        let tall = |b: &Vec<usize>| b.iter().max().unwrap() / w - b.iter().min().unwrap() / w;
        all.sort_by_key(|b| std::cmp::Reverse(tall(b)));
        all.truncate(14);
        for b in all {
            if b.len() < 24 || b.iter().map(|&i| map[i]).sum::<f32>() / (b.len() as f32) < 0.5 { continue }
            let r = b.iter().fold([w, h, 0, 0], |r, &i| [r[0].min(i % w), r[1].min(i / w), r[2].max(i % w + 1), r[3].max(i / w + 1)]);
            let (bw, bh) = ((r[2] - r[0]) as f32, (r[3] - r[1]) as f32);
            let grow = bw * bh * 1.6 / (2. * (bw + bh)); // 模型標的是縮小過的範圍
            let at = [((r[0] as f32 - grow) * sx).max(0.), ((r[1] as f32 - grow) * sy).max(0.), ((r[2] as f32 + grow) * sx).min(pic.width() as f32), ((r[3] as f32 + grow) * sy).min(pic.height() as f32)];
            let (cw, ch) = ((at[2] - at[0]) as u32, (at[3] - at[1]) as u32);
            if cw < 4 || ch < 4 { continue }
            let line = crop_imm(pic, at[0] as u32, at[1] as u32, cw, ch).to_image();
            let lw = ((48. * cw as f32 / ch as f32).ceil() as u32).clamp(48, 1600);
            let mut wide = image::RgbImage::from_pixel(lw.max(320), 48, image::Rgb([128; 3]));
            image::imageops::replace(&mut wide, &resize(&line, lw, 48, Triangle), 0, 0);
            let (s, p) = infer(&self.rec, tensor(&wide, [0.5; 3], [0.5; 3]))?;
            let n = *s.last().unwrap_or(&1);
            let (mut text, mut last, mut sum, mut count) = (String::new(), 0, 0., 0);
            for q in p.chunks_exact(n) {
                let (k, v) = q.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
                if k > 0 && k != last { text += self.words.get(k - 1).copied().unwrap_or(" "); sum += v; count += 1 }
                last = k;
            }
            if count > 0 { out.push(Text { text: text.trim().into(), sure: sum / count as f32, at }) }
        }
        Ok(out)
    }
}
