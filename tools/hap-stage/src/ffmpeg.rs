//! MP4（H.264／H.265）與高畫質 DXV：由旁邊的 ffmpeg 解碼成像素。只用來產生順播檔與暫停時的原始畫質。
use crate::hap::{Clip, Kind, Res};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{mpsc, OnceLock};

/// 程式旁的 ffmpeg 優先，其次系統安裝的
fn tool() -> Option<&'static PathBuf> {
    static T: OnceLock<Option<PathBuf>> = OnceLock::new();
    T.get_or_init(|| {
        let near = std::env::current_exe().ok()?.with_file_name(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
        [near, "ffmpeg".into()].into_iter().find(|p| command(p).arg("-version").stdout(Stdio::null()).status().is_ok_and(|s| s.success()))
    }).as_ref()
}

fn command(p: &PathBuf) -> Command {
    let mut c = Command::new(p);
    c.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // 不跳出黑色視窗
    c
}

pub fn ready() -> bool { tool().is_some() }

pub struct Reader { child: Child, out: ChildStdout, times: Option<mpsc::Receiver<f64>>, buf: Vec<u8>, w: usize, h: usize, kind: Kind }
impl Drop for Reader {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
}

impl Reader {
    /// 縮成 w×h 輸出。`one` 只取那一格；None 從頭到尾依序輸出，並附上每格的時間
    pub fn new(c: &Clip, one: Option<usize>, w: u32, h: u32) -> Res<Reader> {
        let mut cmd = command(tool().ok_or("找不到 ffmpeg，請把它和程式放在同一個資料夾")?);
        cmd.args(["-v", "error", "-nostdin"]);
        // 有缺格時，第幾筆影格不等於時間軸上的第幾格
        let from = one.unwrap_or(0);
        let at = c.frames.iter().position(|&s| s == from as u32).unwrap_or(from);
        if from > 0 { cmd.arg("-ss").arg(format!("{:.6}", (at as f64 - 0.5) / c.fps)); }
        // 整支檢查時，壞掉的影格直接不輸出，由時間找出是哪幾格；不讓解碼器用猜的補畫面
        if one.is_none() { cmd.args(["-err_detect", "explode"]); }
        cmd.arg("-i").arg(&c.path).args(["-map", "0:v:0", "-fps_mode", "passthrough"]);
        if one.is_some() { cmd.args(["-frames:v", "1"]); } else { cmd.args(["-stats_enc_pre", "pipe:2", "-stats_enc_pre_fmt", "T={t}"]).stderr(Stdio::piped()); }
        // DXV 的 YCoCg 不經 ffmpeg 轉色，自己換算。swscale 不接受 ycgco 標籤，先改標成 bt709（只改標籤，數值不變）
        let vf = match c.kind {
            Kind::DxvHq => format!("setparams=colorspace=bt709:range=tv,scale={w}:{h}:flags=area,format=yuva444p"),
            _ => format!("scale={w}:{h}:flags=area:in_color_matrix=bt709,format=rgba"),
        };
        let mut child = cmd.args(["-vf", &vf, "-f", "rawvideo", "-"]).stdout(Stdio::piped()).spawn().map_err(|e| format!("ffmpeg 無法執行：{e}"))?;
        let out = child.stdout.take().unwrap();
        let times = child.stderr.take().map(|e| {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let (mut e, mut l) = (BufReader::new(e), vec![]);
                // 其餘訊息也要讀掉，不然管線塞滿會卡住
                while e.read_until(b'\n', &mut l).is_ok_and(|n| n > 0) {
                    let s = String::from_utf8_lossy(&l);
                    if let Some(t) = s.rfind("T=").and_then(|i| s[i + 2..].trim().parse().ok()) { if tx.send(t).is_err() { return } }
                    l.clear();
                }
            });
            rx
        });
        Ok(Reader { child, out, times, buf: vec![0; (w * h * 4) as usize], w: w as usize, h: h as usize, kind: c.kind })
    }

    /// 下一格 RGBA 與它的時間（秒）；沒有了回傳 None
    pub fn next(&mut self, out: &mut Vec<u8>) -> Option<f64> {
        self.out.read_exact(&mut self.buf).ok()?;
        let t = match &self.times { Some(r) => r.recv().ok()?, None => 0. };
        if self.kind != Kind::DxvHq { std::mem::swap(out, &mut self.buf); self.buf.resize(out.len(), 0); return Some(t) }
        let n = self.w * self.h;
        out.resize(n * 4, 0);
        let (y, rest) = self.buf.split_at(n);
        let (cg, rest) = rest.split_at(n);
        let (co, a) = rest.split_at(n);
        for (i, p) in out.chunks_exact_mut(4).enumerate() {
            let (y, cg, co) = (y[i] as i32, cg[i] as i32 - 128, co[i] as i32 - 128);
            for (k, v) in [y - cg + co, y + cg, y - cg - co].into_iter().enumerate() { p[k] = v.clamp(0, 255) as u8 }
            p[3] = a[i];
        }
        Some(t)
    }
}
